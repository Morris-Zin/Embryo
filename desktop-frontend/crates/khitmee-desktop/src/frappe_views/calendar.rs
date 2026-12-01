use chrono::{Datelike, Duration, NaiveDate, Weekday};
use khitmee_erp::views::{CalendarEvent, CalendarFieldMap};
use khitmee_erp::ErpClient;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalendarMode {
    Month,
    Week,
}

impl CalendarMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            CalendarMode::Month => "month",
            CalendarMode::Week => "week",
        }
    }

    pub fn from_str(value: &str) -> Self {
        if value.eq_ignore_ascii_case("week") {
            CalendarMode::Week
        } else {
            CalendarMode::Month
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEventPillViewModel {
    pub id: String,
    pub title: String,
    pub time_label: String,
    pub color_theme: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    pub field_map: CalendarFieldMap,
    pub events: Vec<CalendarEvent>,
    pub cells: Vec<CalendarCellViewModel>,
    pub period_label: String,
    pub status_message: String,
    pub loading: bool,
}

impl CalendarViewState {
    pub fn new(doctype: &str, today: NaiveDate) -> Self {
        let mut state = Self {
            doctype: doctype.to_owned(),
            anchor_date: today,
            today,
            mode: CalendarMode::Month,
            field_map: CalendarFieldMap::default(),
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
        }
    }

    pub fn prev_period(&mut self) {
        self.anchor_date = match self.mode {
            CalendarMode::Month => shift_months(self.anchor_date, -1),
            CalendarMode::Week => self.anchor_date - Duration::days(7),
        };
        self.rebuild_grid();
    }

    pub fn next_period(&mut self) {
        self.anchor_date = match self.mode {
            CalendarMode::Month => shift_months(self.anchor_date, 1),
            CalendarMode::Week => self.anchor_date + Duration::days(7),
        };
        self.rebuild_grid();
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
        let (start, end) = self.visible_range();
        let start_str = format!("{} 00:00:00", start.format("%Y-%m-%d"));
        let end_str = format!("{} 23:59:59", end.format("%Y-%m-%d"));
        let events = client
            .get_calendar_events(&self.doctype, &start_str, &end_str, &self.field_map, None)
            .map_err(|err| format!("Failed to load calendar events for {}: {err}", self.doctype))?;
        self.status_message = if events.is_empty() {
            "No events in range".to_owned()
        } else {
            format!("{} events", events.len())
        };
        self.set_events(events);
        self.loading = false;
        Ok(())
    }

    pub fn rebuild_grid(&mut self) {
        let (start, end) = self.visible_range();
        self.period_label = match self.mode {
            CalendarMode::Month => format!(
                "{} {}",
                month_name(self.anchor_date.month()),
                self.anchor_date.year()
            ),
            CalendarMode::Week => format!(
                "{} {} – {} {}, {}",
                month_short_name(start.month()),
                start.day(),
                month_short_name(end.month()),
                end.day(),
                end.year()
            ),
        };

        let mut by_day: HashMap<NaiveDate, Vec<CalendarEventPillViewModel>> = HashMap::new();
        for ev in &self.events {
            let Some(ev_start) = parse_iso_date_prefix(&ev.start) else {
                continue;
            };
            let ev_end = parse_iso_date_prefix(&ev.end)
                .filter(|d| *d >= ev_start)
                .unwrap_or(ev_start);
            let clamped_start = ev_start.max(start);
            let clamped_end = ev_end.min(end);
            if clamped_start > clamped_end {
                continue;
            }
            let time_label = if ev.all_day {
                String::new()
            } else {
                extract_hhmm(&ev.start)
            };
            let theme = normalize_event_theme(&ev.color, &ev.status);
            let mut cursor = clamped_start;
            while cursor <= clamped_end {
                by_day
                    .entry(cursor)
                    .or_default()
                    .push(CalendarEventPillViewModel {
                        id: ev.id.clone(),
                        title: ev.title.clone(),
                        time_label: if cursor == ev_start {
                            time_label.clone()
                        } else {
                            String::new()
                        },
                        color_theme: theme.clone(),
                    });
                cursor += Duration::days(1);
            }
        }

        let max_visible = match self.mode {
            CalendarMode::Month => 3,
            CalendarMode::Week => 10,
        };
        let total_days = (end - start).num_days() + 1;
        let mut cells = Vec::with_capacity(total_days as usize);
        for offset in 0..total_days {
            let date = start + Duration::days(offset);
            let row = (offset / 7) as i32;
            let col = (offset % 7) as i32;
            let mut day_events = by_day.remove(&date).unwrap_or_default();
            let overflow_count = day_events.len().saturating_sub(max_visible);
            day_events.truncate(max_visible);
            cells.push(CalendarCellViewModel {
                date_iso: date.format("%Y-%m-%d").to_string(),
                day_number: date.day().to_string(),
                in_current_month: date.month() == self.anchor_date.month()
                    && date.year() == self.anchor_date.year(),
                is_today: date == self.today,
                row,
                col,
                overflow_text: if overflow_count > 0 {
                    format!("+{overflow_count} more")
                } else {
                    String::new()
                },
                events: day_events,
            });
        }
        self.cells = cells;
    }
}

pub fn month_grid_bounds(anchor: NaiveDate) -> (NaiveDate, NaiveDate) {
    let first_of_month =
        NaiveDate::from_ymd_opt(anchor.year(), anchor.month(), 1).unwrap_or(anchor);
    let offset = weekday_sunday_index(first_of_month.weekday()) as i64;
    let start = first_of_month - Duration::days(offset);
    let end = start + Duration::days(41); // 6 rows x 7 cols
    (start, end)
}

pub fn week_grid_bounds(anchor: NaiveDate) -> (NaiveDate, NaiveDate) {
    let offset = weekday_sunday_index(anchor.weekday()) as i64;
    let start = anchor - Duration::days(offset);
    let end = start + Duration::days(6);
    (start, end)
}

fn weekday_sunday_index(weekday: Weekday) -> u32 {
    weekday.num_days_from_sunday()
}

pub fn shift_months(date: NaiveDate, delta_months: i32) -> NaiveDate {
    let total_months = date.year() * 12 + (date.month() as i32 - 1) + delta_months;
    let year = total_months.div_euclid(12);
    let month = (total_months.rem_euclid(12) + 1) as u32;
    let max_day = days_in_month(year, month);
    let day = date.day().min(max_day);
    NaiveDate::from_ymd_opt(year, month, day).unwrap_or(date)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next_first = NaiveDate::from_ymd_opt(next_year, next_month, 1).unwrap();
    (next_first - Duration::days(1)).day()
}

fn parse_iso_date_prefix(raw: &str) -> Option<NaiveDate> {
    let prefix = raw.trim().get(0..10)?;
    NaiveDate::parse_from_str(prefix, "%Y-%m-%d").ok()
}

fn extract_hhmm(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 16 {
        let sep = trimmed.as_bytes()[10];
        if sep == b' ' || sep == b'T' {
            let hhmm = &trimmed[11..16];
            if hhmm != "00:00" {
                return hhmm.to_owned();
            }
        }
    }
    String::new()
}

fn normalize_event_theme(color: &str, status: &str) -> String {
    let c = color.trim().to_ascii_lowercase();
    if matches!(c.as_str(), "green" | "blue" | "red" | "amber" | "purple") {
        return c;
    }
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "paid" | "closed" | "submitted" => "green".to_owned(),
        "overdue" | "cancelled" | "rejected" => "red".to_owned(),
        "pending" | "unpaid" | "draft" | "working" => "amber".to_owned(),
        _ => "blue".to_owned(),
    }
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "",
    }
}

fn month_short_name(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_42_cell_month_grid_and_navigates_months() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut state = CalendarViewState::new("Event", today);
        assert_eq!(state.period_label, "December 2026");
        assert_eq!(state.cells.len(), 42);
        assert!(state.cells.iter().any(|c| c.date_iso == "2026-12-01" && c.is_today));

        state.next_period();
        assert_eq!(state.period_label, "January 2027");
        assert_eq!(state.cells.len(), 42);

        state.prev_period();
        assert_eq!(state.period_label, "December 2026");

        state.set_mode(CalendarMode::Week);
        assert_eq!(state.cells.len(), 7);
    }

    #[test]
    fn maps_multiday_events_and_overflow_count() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut state = CalendarViewState::new("Task", today);
        state.set_events(vec![
            CalendarEvent {
                id: "EV-1".to_owned(),
                title: "Kickoff".to_owned(),
                start: "2026-12-02 09:30:00".to_owned(),
                end: "2026-12-03 17:00:00".to_owned(),
                all_day: false,
                status: "Open".to_owned(),
                color: "blue".to_owned(),
            },
            CalendarEvent {
                id: "EV-2".to_owned(),
                title: "Review 1".to_owned(),
                start: "2026-12-02".to_owned(),
                end: "2026-12-02".to_owned(),
                all_day: true,
                status: "Completed".to_owned(),
                color: "".to_owned(),
            },
            CalendarEvent {
                id: "EV-3".to_owned(),
                title: "Review 2".to_owned(),
                start: "2026-12-02".to_owned(),
                end: "2026-12-02".to_owned(),
                all_day: true,
                status: "Overdue".to_owned(),
                color: "".to_owned(),
            },
            CalendarEvent {
                id: "EV-4".to_owned(),
                title: "Review 3".to_owned(),
                start: "2026-12-02".to_owned(),
                end: "2026-12-02".to_owned(),
                all_day: true,
                status: "Pending".to_owned(),
                color: "".to_owned(),
            },
        ]);

        let dec2 = state
            .cells
            .iter()
            .find(|c| c.date_iso == "2026-12-02")
            .expect("Dec 2 cell");
        assert_eq!(dec2.events.len(), 3);
        assert_eq!(dec2.events[0].time_label, "09:30");
        assert_eq!(dec2.events[1].color_theme, "green");
        assert_eq!(dec2.events[2].color_theme, "red");
        assert_eq!(dec2.overflow_text, "+1 more");

        let dec3 = state
            .cells
            .iter()
            .find(|c| c.date_iso == "2026-12-03")
            .expect("Dec 3 cell");
        assert_eq!(dec3.events.len(), 1);
        assert_eq!(dec3.events[0].id, "EV-1");
        assert_eq!(dec3.events[0].time_label, "");
    }
}
