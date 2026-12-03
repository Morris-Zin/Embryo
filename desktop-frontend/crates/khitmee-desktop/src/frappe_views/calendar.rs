//! DocType calendar (`/app/<doctype>/view/calendar/default`), see `ORACLE.md`
//! section 3.
//!
//! Month mode has one cell per day. Week and day mode start with one "all-day"
//! cell per day (row 0) followed by 24 rows of hour cells; the first column of
//! each hour row carries the hour label. `cells[0].overflow_text == "current"`
//! marks a range that contains today.

use crate::frappe_views::tidy_error;
use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone, Weekday};
use khitmee_erp::views::{parse_calendar_script, retry_when_busy, CalendarConfig, CalendarEvent};
use khitmee_erp::ErpClient;
use serde_json::Value;

const CURRENT_MARK: &str = "current";

pub fn tape_clock() -> Option<(NaiveDate, Duration)> {
    if !std::env::var("SLINT_BACKEND").ok()?.starts_with("headless-")
        || std::env::var_os("SLINT_MCP_PORT").is_none()
    {
        return None;
    }
    let value = std::env::var("KHITMEE_TAPE_CALENDAR_CLOCK").ok()?;
    let (date, seconds) = value.split_once(',')?;
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let offset = Duration::try_seconds(seconds.parse().ok()?)?;
    Some((date, offset))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarMode {
    Month,
    Week,
    Day,
}

impl CalendarMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            CalendarMode::Month => "month",
            CalendarMode::Week => "week",
            CalendarMode::Day => "day",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "week" => CalendarMode::Week,
            "day" => CalendarMode::Day,
            _ => CalendarMode::Month,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarEventPillViewModel {
    pub id: String,
    pub title: String,
    pub time_label: String,
    pub color_theme: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarCellViewModel {
    pub date_iso: String,
    pub day_number: String,
    pub in_current_month: bool,
    pub is_today: bool,
    pub row: i32,
    pub col: i32,
    pub overflow_text: String,
    pub events: Vec<CalendarEventPillViewModel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarViewState {
    pub doctype: String,
    pub anchor_date: NaiveDate,
    pub today: NaiveDate,
    pub mode: CalendarMode,
    /// Calendar mapping of `config_doctype`.
    pub config: CalendarConfig,
    config_doctype: String,
    pub system_zone: Option<chrono_tz::Tz>,
    pub sort_field: String,
    pub sort_descending: bool,
    pub filters: Vec<Value>,
    pub events: Vec<CalendarEvent>,
    pub cells: Vec<CalendarCellViewModel>,
    pub period_label: String,
    pub status_message: String,
    pub loading: bool,
}

/// The DocType's calendar script, else the web's default `start`/`end` mapping
/// (which the server rejects for DocTypes without such fields, as on the web).
pub fn calendar_config(metadata: &Value, doctype: &str) -> CalendarConfig {
    let document = calendar_metadata(metadata, doctype);
    parse_calendar_script(document["__calendar_js"].as_str().unwrap_or_default(), doctype)
        .unwrap_or_else(|| {
            let mut config = CalendarConfig::default();
            config.field_map.title = document["title_field"].as_str().unwrap_or_default().to_owned();
            config
        })
}

fn calendar_metadata<'a>(metadata: &'a Value, doctype: &str) -> &'a Value {
    metadata
        .get("docs")
        .and_then(Value::as_array)
        .and_then(|docs| {
            docs.iter()
                .find(|doc| doc.get("name").and_then(Value::as_str) == Some(doctype))
        })
        .unwrap_or(&Value::Null)
}

impl CalendarViewState {
    pub fn new(doctype: &str, today: NaiveDate) -> Self {
        let mut state = Self {
            doctype: doctype.to_owned(),
            anchor_date: today,
            today,
            mode: CalendarMode::Month,
            config: CalendarConfig::default(),
            config_doctype: String::new(),
            system_zone: None,
            sort_field: String::new(),
            sort_descending: true,
            filters: Vec::new(),
            events: Vec::new(),
            cells: Vec::new(),
            period_label: String::new(),
            status_message: String::new(),
            loading: false,
        };
        state.rebuild_grid();
        state
    }

    pub fn visible_range(&self) -> (NaiveDate, NaiveDate) {
        match self.mode {
            CalendarMode::Month => month_grid_bounds(self.anchor_date),
            CalendarMode::Week => week_grid_bounds(self.anchor_date),
            CalendarMode::Day => (self.anchor_date, self.anchor_date),
        }
    }

    fn shift(&mut self, direction: i32) {
        self.anchor_date = match self.mode {
            CalendarMode::Month => shift_months(self.anchor_date, direction),
            CalendarMode::Week => self.anchor_date + Duration::days(7 * i64::from(direction)),
            CalendarMode::Day => self.anchor_date + Duration::days(i64::from(direction)),
        };
        // Events of the previous range must not linger if the reload fails.
        self.rebuild_grid();
    }

    pub fn prev_period(&mut self) {
        self.shift(-1);
    }

    pub fn next_period(&mut self) {
        self.shift(1);
    }

    pub fn go_today(&mut self) {
        self.anchor_date = self.today;
        self.rebuild_grid();
    }

    pub fn set_mode(&mut self, mode: CalendarMode) {
        self.mode = mode;
        self.rebuild_grid();
    }

    pub fn set_events(&mut self, events: Vec<CalendarEvent>) {
        self.events = events;
        self.rebuild_grid();
    }

    pub fn load_from_erp(&mut self, client: &ErpClient) -> Result<(), String> {
        self.loading = false;
        match self.fetch(client) {
            Ok(events) => {
                self.status_message.clear();
                self.set_events(events);
                Ok(())
            }
            Err(message) => {
                self.status_message = message.clone();
                self.set_events(Vec::new());
                Err(message)
            }
        }
    }

    fn fetch(&mut self, client: &ErpClient) -> Result<Vec<CalendarEvent>, String> {
        // The web shows the server's sentence alone.
        let failed = |err: String| tidy_error(&err);
        if self.config_doctype != self.doctype {
            let metadata = retry_when_busy(|| client.doctype_metadata_with_parent(&self.doctype))
                .map_err(|err| failed(err.to_string()))?;
            self.config = calendar_config(&metadata, &self.doctype);
            let document = calendar_metadata(&metadata, &self.doctype);
            self.sort_field = document["sort_field"].as_str()
                .filter(|field| !field.is_empty()).unwrap_or("creation").to_owned();
            self.sort_descending = !document["sort_order"].as_str()
                .is_some_and(|order| order.eq_ignore_ascii_case("asc"));
            self.config_doctype = self.doctype.clone();
        }
        let (start, end) = self.visible_range();
        let tape_offset = tape_clock().map(|(_, offset)| offset);
        let stamp = |date: NaiveDate| {
            let midnight = date.and_time(chrono::NaiveTime::MIN);
            if let Some(offset) = tape_offset {
                return (midnight + offset).format("%Y-%m-%d %H:%M:%S").to_string();
            }
            let local = Local.from_local_datetime(&midnight).earliest();
            let server_time = self.system_zone.zip(local)
                .map_or(midnight, |(zone, time)| time.with_timezone(&zone).naive_local());
            server_time.format("%Y-%m-%d %H:%M:%S").to_string()
        };
        let (from, to) = (stamp(start), stamp(end + Duration::days(1)));
        let order = if self.sort_descending { "desc" } else { "asc" };
        let order_by = format!("`tab{}`.`{}` {order}", self.doctype, self.sort_field);
        let filters = Value::Array(self.filters.clone());
        retry_when_busy(|| {
            client.get_calendar_events(&self.doctype, &from, &to, &self.config, &filters, &order_by)
        }).map_err(|err| failed(err.to_string()))
    }

    fn label(&self) -> String {
        let (start, end) = self.visible_range();
        let long = |date: NaiveDate| {
            format!(
                "{} {}, {}",
                month_name(date.month()),
                date.day(),
                date.year()
            )
        };
        match self.mode {
            CalendarMode::Month => format!(
                "{} {}",
                month_name(self.anchor_date.month()),
                self.anchor_date.year()
            ),
            CalendarMode::Day => long(self.anchor_date),
            CalendarMode::Week if start.year() != end.year() => format!(
                "{} {}, {} – {} {}, {}",
                short_month(start.month()),
                start.day(),
                start.year(),
                short_month(end.month()),
                end.day(),
                end.year()
            ),
            CalendarMode::Week => format!(
                "{} {} – {} {}, {}",
                short_month(start.month()),
                start.day(),
                short_month(end.month()),
                end.day(),
                end.year()
            ),
        }
    }

    pub fn rebuild_grid(&mut self) {
        let (start, end) = self.visible_range();
        self.period_label = self.label();
        let days: Vec<NaiveDate> = (0..=(end - start).num_days())
            .map(|offset| start + Duration::days(offset))
            .collect();
        let mut events: Vec<&CalendarEvent> = self.events.iter().collect();
        events.sort_by_key(|event| (!event.all_day, event.start.clone()));
        // (day, hour) -> pills; hour -1 is the all-day / month slot.
        let mut slots: std::collections::HashMap<(NaiveDate, i32), Vec<CalendarEventPillViewModel>> =
            std::collections::HashMap::new();
        for event in events {
            let Some(first) = parse_date(&event.start) else {
                continue;
            };
            let last = parse_date(&event.end)
                .filter(|date| *date >= first)
                .unwrap_or(first);
            for day in days.iter().filter(|day| **day >= first && **day <= last) {
                let timed = !event.all_day && *day == first;
                let time = if timed { time_of(&event.start) } else { None };
                let hour = match (self.mode, time) {
                    (CalendarMode::Month, _) | (_, None) => -1,
                    (_, Some((hour, _))) => hour as i32,
                };
                slots
                    .entry((*day, hour))
                    .or_default()
                    .push(CalendarEventPillViewModel {
                        id: event.id.clone(),
                        title: event.title.clone(),
                        time_label: time
                            .map(|(hour, minute)| clock_label(hour, minute))
                            .unwrap_or_default(),
                        color_theme: event_theme(&event.color, &event.status),
                    });
            }
        }

        let mut cell = |date: NaiveDate, row: i32, col: usize, hour: i32, label: String| {
            CalendarCellViewModel {
                date_iso: date.format("%Y-%m-%d").to_string(),
                day_number: label,
                in_current_month: self.mode != CalendarMode::Month
                    || (date.month() == self.anchor_date.month()
                        && date.year() == self.anchor_date.year()),
                is_today: date == self.today,
                row,
                col: col as i32,
                overflow_text: String::new(),
                events: slots.remove(&(date, hour)).unwrap_or_default(),
            }
        };
        let mut cells = Vec::new();
        if self.mode == CalendarMode::Month {
            for (offset, date) in days.iter().enumerate() {
                cells.push(cell(
                    *date,
                    (offset / 7) as i32,
                    offset % 7,
                    -1,
                    date.day().to_string(),
                ));
            }
        } else {
            for (col, date) in days.iter().enumerate() {
                let label = format!(
                    "{} {}/{}",
                    short_weekday(date.weekday()),
                    date.month(),
                    date.day()
                );
                cells.push(cell(*date, 0, col, -1, label));
            }
            for hour in 0..24 {
                for (col, date) in days.iter().enumerate() {
                    let label = if col == 0 {
                        clock_label(hour as u32, 0)
                    } else {
                        String::new()
                    };
                    cells.push(cell(*date, hour + 1, col, hour, label));
                }
            }
        }
        let current = match self.mode {
            CalendarMode::Month => {
                (self.today.year(), self.today.month())
                    == (self.anchor_date.year(), self.anchor_date.month())
            }
            _ => self.today >= start && self.today <= end,
        };
        if let Some(first) = cells.first_mut() {
            if current {
                first.overflow_text = CURRENT_MARK.to_owned();
            }
        }
        self.cells = cells;
    }
}

/// Six Sunday-first weeks, as the web month view shows.
pub fn month_grid_bounds(anchor: NaiveDate) -> (NaiveDate, NaiveDate) {
    let first = NaiveDate::from_ymd_opt(anchor.year(), anchor.month(), 1).unwrap_or(anchor);
    let (start, _) = week_grid_bounds(first);
    (start, start + Duration::days(41))
}

pub fn week_grid_bounds(anchor: NaiveDate) -> (NaiveDate, NaiveDate) {
    let start = anchor - Duration::days(i64::from(anchor.weekday().num_days_from_sunday()));
    (start, start + Duration::days(6))
}

pub fn shift_months(date: NaiveDate, delta_months: i32) -> NaiveDate {
    let total = date.year() * 12 + date.month0() as i32 + delta_months;
    let (year, month) = (total.div_euclid(12), total.rem_euclid(12) as u32 + 1);
    (1..=date.day())
        .rev()
        .find_map(|day| NaiveDate::from_ymd_opt(year, month, day))
        .unwrap_or(date)
}

fn parse_date(raw: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(raw.trim().get(0..10)?, "%Y-%m-%d").ok()
}

fn time_of(raw: &str) -> Option<(u32, u32)> {
    let time = raw.trim().get(11..16)?;
    let (hour, minute) = time.split_once(':')?;
    let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some((hour, minute))
}

fn clock_label(hour: u32, minute: u32) -> String {
    let suffix = if hour < 12 { "am" } else { "pm" };
    let hour = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    if minute == 0 {
        format!("{hour}{suffix}")
    } else {
        format!("{hour}:{minute:02}{suffix}")
    }
}

/// Pill colour: the event's own colour, else its status, else blue.
pub fn event_theme(color: &str, status: &str) -> String {
    let color = color.trim().to_ascii_lowercase();
    if matches!(color.as_str(), "green" | "blue" | "red" | "amber") {
        return color;
    }
    if let Some(hex) = color.strip_prefix('#').filter(|hex| hex.len() == 6) {
        if let Ok(rgb) = u32::from_str_radix(hex, 16) {
            let (red, green, blue) = (rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255);
            return if blue >= red && blue >= green {
                "blue"
            } else if green >= red {
                "green"
            } else if green * 2 > red {
                "amber"
            } else {
                "red"
            }
            .to_owned();
        }
    }
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "closed" | "public" => "green",
        "overdue" | "cancelled" => "red",
        "pending" => "amber",
        _ => "blue",
    }
    .to_owned()
}

fn month_name(month: u32) -> &'static str {
    [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ][(month.clamp(1, 12) - 1) as usize]
}

fn short_month(month: u32) -> &'static str {
    &month_name(month)[..3]
}

fn short_weekday(weekday: Weekday) -> &'static str {
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][weekday.num_days_from_sunday() as usize]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn event(id: &str, start: &str, end: &str, all_day: bool) -> CalendarEvent {
        CalendarEvent {
            id: id.to_owned(),
            title: id.to_owned(),
            start: start.to_owned(),
            end: end.to_owned(),
            all_day,
            status: String::new(),
            color: String::new(),
        }
    }

    #[test]
    fn month_grid_matches_the_web_range() {
        let state = CalendarViewState::new("ToDo", date(2026, 12, 2));
        assert_eq!(state.period_label, "December 2026");
        assert_eq!(state.cells.len(), 42);
        assert_eq!(state.cells[0].date_iso, "2026-11-29");
        assert_eq!(state.cells[41].date_iso, "2027-01-09");
        assert!(!state.cells[0].in_current_month);
        assert_eq!(state.cells[0].overflow_text, CURRENT_MARK);
        assert!(state.cells[3].is_today);
    }

    #[test]
    fn navigation_updates_labels_and_today_mark() {
        let mut state = CalendarViewState::new("ToDo", date(2026, 12, 2));
        state.next_period();
        assert_eq!(state.period_label, "January 2027");
        assert_eq!(state.cells[0].overflow_text, "");
        state.go_today();
        state.set_mode(CalendarMode::Week);
        assert_eq!(state.period_label, "Nov 29 – Dec 5, 2026");
        state.set_mode(CalendarMode::Day);
        assert_eq!(state.period_label, "December 2, 2026");
        assert_eq!(state.cells.len(), 25);
        state.set_mode(CalendarMode::from_str("week"));
        state.anchor_date = date(2026, 12, 30);
        state.rebuild_grid();
        assert_eq!(state.period_label, "Dec 27, 2026 – Jan 2, 2027");
        assert_eq!(shift_months(date(2026, 1, 31), 1), date(2026, 2, 28));
    }

    #[test]
    fn events_land_in_day_and_hour_cells() {
        let mut state = CalendarViewState::new("Event", date(2026, 12, 2));
        state.set_events(vec![
            event("late", "2026-12-02 14:30:00", "2026-12-02 15:00:00", false),
            event("span", "2026-12-02", "2026-12-04", true),
            event("bad", "nonsense", "", false),
        ]);
        let on = |state: &CalendarViewState, iso: &str, row: i32| {
            state
                .cells
                .iter()
                .find(|cell| cell.date_iso == iso && cell.row == row)
                .unwrap()
                .events
                .iter()
                .map(|pill| format!("{}{}", pill.time_label, pill.id))
                .collect::<Vec<_>>()
        };
        assert_eq!(on(&state, "2026-12-02", 0), ["span", "2:30pmlate"]);
        assert_eq!(on(&state, "2026-12-04", 0), ["span"]);
        state.set_mode(CalendarMode::Week);
        assert_eq!(state.cells.len(), 7 + 24 * 7);
        assert_eq!(state.cells[3].day_number, "Wed 12/2");
        assert_eq!(on(&state, "2026-12-02", 0), ["span"]);
        assert_eq!(on(&state, "2026-12-02", 15), ["2:30pmlate"]);
        assert_eq!(state.cells[7 + 6 * 7].day_number, "6am");
    }

    #[test]
    fn config_comes_from_the_calendar_script_or_the_web_default() {
        let metadata = json!({"docs": [{"name": "Task", "title_field": "subject", "__calendar_js":
            "frappe.views.calendar[\"Task\"] = {\n field_map: {\n start: \"exp_start_date\",\n end: \"exp_end_date\",\n id: \"name\",\n title: \"subject\",\n allDay: \"allDay\",\n },\n get_events_method: \"frappe.desk.calendar.get_events\",\n};"}]});
        let config = calendar_config(&metadata, "Task");
        assert_eq!(config.field_map.start, "exp_start_date");
        assert_eq!(config.field_map.title, "subject");
        let fallback = calendar_config(&json!({"docs": [{"name": "Sales Invoice", "title_field": "customer_name"}]}), "Sales Invoice");
        assert_eq!(fallback.field_map.start, "start");
        assert_eq!(fallback.field_map.title, "customer_name");
        assert_eq!(fallback.events_method, "frappe.desk.calendar.get_events");
    }

    #[test]
    fn themes_colours() {
        assert_eq!(event_theme("#e24c4c", ""), "red");
        assert_eq!(event_theme("#2490ef", ""), "blue");
        assert_eq!(event_theme("", "Completed"), "green");
        assert_eq!(event_theme("#zzzzzz", ""), "blue");
    }
}
