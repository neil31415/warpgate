//! Absolute and weekly access windows for tickets.
//!
//! A one-time window is an inclusive UTC range. A weekly schedule is civil
//! time in an explicit IANA timezone: the local start is inclusive and the
//! local end is exclusive, and a `to` earlier than `from` crosses midnight.
//! Evaluation uses the offset in force at the instant, so a spring-forward
//! gap simply never occurs and a fall-back fold matches both times the clock
//! shows that time of day.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::str::FromStr;

use chrono::{Datelike, NaiveTime, Timelike};
use poem_openapi::{Enum, Object};
use sea_orm::FromJsonQueryResult;
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

/// Shown to a client that presented a real ticket outside its window.
pub const OUTSIDE_ACCESS_WINDOW: &str = "outside allowed access window";

/// Shortest ticket, matching the self-service duration floor.
pub const MIN_TICKET_DURATION_SECONDS: i64 = 60;

/// How long an approved duration-only request waits for activation.
pub const DEFAULT_ACTIVATION_GRACE_SECONDS: i64 = 86_400;

/// Longest overall span of a recurring schedule when the setting is untouched.
pub const DEFAULT_MAX_SCHEDULE_LENGTH_SECONDS: i64 = 90 * 24 * 60 * 60;

/// A day the weekly window is allowed to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "lowercase")]
#[oai(rename_all = "lowercase")]
pub enum ScheduleWeekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl ScheduleWeekday {
    const fn previous(self) -> Self {
        match self {
            Self::Mon => Self::Sun,
            Self::Tue => Self::Mon,
            Self::Wed => Self::Tue,
            Self::Thu => Self::Wed,
            Self::Fri => Self::Thu,
            Self::Sat => Self::Fri,
            Self::Sun => Self::Sat,
        }
    }

    const fn from_chrono(day: chrono::Weekday) -> Self {
        match day {
            chrono::Weekday::Mon => Self::Mon,
            chrono::Weekday::Tue => Self::Tue,
            chrono::Weekday::Wed => Self::Wed,
            chrono::Weekday::Thu => Self::Thu,
            chrono::Weekday::Fri => Self::Fri,
            chrono::Weekday::Sat => Self::Sat,
            chrono::Weekday::Sun => Self::Sun,
        }
    }
}

/// Weekly civil-time window. Stored on tickets and ticket requests as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Object, FromJsonQueryResult)]
#[oai(rename = "WeeklySchedule")]
pub struct WeeklySchedule {
    /// Days the window opens, in `timezone`.
    pub days: Vec<ScheduleWeekday>,
    /// Inclusive local start, `HH:MM` (24-hour, zero-padded).
    pub from: String,
    /// Exclusive local end, `HH:MM`. An earlier time than `from` crosses midnight.
    pub to: String,
    /// Canonical IANA name, for example `Europe/Berlin`.
    pub timezone: String,
}

impl WeeklySchedule {
    /// Checks the schedule itself. `max_occurrence_seconds` caps one day's
    /// window (the ticket duration limit); `None` leaves the day uncapped
    /// apart from being shorter than 24 hours.
    pub fn validate(&self, max_occurrence_seconds: Option<i64>) -> Result<(), String> {
        if self.days.is_empty() {
            return Err("schedule needs at least one day".into());
        }
        if self.days.len() > 7 {
            return Err("schedule lists too many days".into());
        }
        let mut seen = HashSet::new();
        for day in &self.days {
            if !seen.insert(*day) {
                return Err("schedule lists a day more than once".into());
            }
        }
        known_timezone(&self.timezone)?;
        let length = window_seconds(&self.from, &self.to)?;
        if length < MIN_TICKET_DURATION_SECONDS {
            return Err("schedule window must be at least 60 seconds".into());
        }
        if let Some(max) = max_occurrence_seconds
            && length > max
        {
            return Err(format!(
                "schedule window exceeds maximum ticket duration of {max} seconds"
            ));
        }
        Ok(())
    }

    /// Whether `at` falls inside this weekly window. An unparsable schedule
    /// matches nothing, so a corrupt row cannot admit a connection.
    pub fn contains(&self, at: OffsetDateTime) -> bool {
        let Some(local) = civil_time(&self.timezone, at) else {
            return false;
        };
        let Ok(length_from) = parse_hhmm(&self.from) else {
            return false;
        };
        let Ok(length_to) = parse_hhmm(&self.to) else {
            return false;
        };
        if self.days.is_empty() || length_from == length_to {
            return false;
        }
        let tod = local.time();
        let today = ScheduleWeekday::from_chrono(local.weekday());
        if length_from < length_to {
            self.days.contains(&today) && tod >= length_from && tod < length_to
        } else {
            (self.days.contains(&today) && tod >= length_from)
                || (self.days.contains(&today.previous()) && tod < length_to)
        }
    }

    pub fn summary(&self) -> String {
        let mut days = String::new();
        for (index, day) in self.days.iter().enumerate() {
            if index > 0 {
                days.push_str(", ");
            }
            let _ = write!(days, "{}", weekday_label(*day));
        }
        format!("{days} {}-{} {}", self.from, self.to, self.timezone)
    }
}

const fn weekday_label(day: ScheduleWeekday) -> &'static str {
    match day {
        ScheduleWeekday::Mon => "Mon",
        ScheduleWeekday::Tue => "Tue",
        ScheduleWeekday::Wed => "Wed",
        ScheduleWeekday::Thu => "Thu",
        ScheduleWeekday::Fri => "Fri",
        ScheduleWeekday::Sat => "Sat",
        ScheduleWeekday::Sun => "Sun",
    }
}

/// The absolute bounds plus an optional weekly filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketWindow {
    pub valid_from: Option<OffsetDateTime>,
    pub valid_until: Option<OffsetDateTime>,
    pub schedule: Option<WeeklySchedule>,
}

impl TicketWindow {
    /// Inclusive on both absolute ends, matching the existing expiry check
    /// (`expiry < now` is expired, so the expiry instant itself is still valid).
    pub fn allows(&self, at: OffsetDateTime) -> bool {
        if let Some(from) = self.valid_from
            && at < from
        {
            return false;
        }
        if let Some(until) = self.valid_until
            && at > until
        {
            return false;
        }
        if let Some(schedule) = &self.schedule
            && !schedule.contains(at)
        {
            return false;
        }
        true
    }

    /// Legacy tickets carry only an expiry. A start time or a weekly schedule
    /// is what makes a rejection "outside allowed access window".
    pub const fn has_access_window(&self) -> bool {
        self.valid_from.is_some() || self.schedule.is_some()
    }
}

/// What the requester asked for, before it is normalised.
#[derive(Debug, Clone, Default)]
pub struct WindowRequest {
    pub duration_seconds: Option<i64>,
    pub valid_from: Option<OffsetDateTime>,
    pub valid_until: Option<OffsetDateTime>,
    pub timezone: Option<String>,
    pub schedule: Option<WeeklySchedule>,
}

/// Caps applied while normalising a window.
pub struct WindowLimits {
    pub max_duration_seconds: Option<i64>,
    pub max_schedule_length_seconds: i64,
    pub now: OffsetDateTime,
    /// Admin-issued tickets that only set an expiry keep that historical
    /// behaviour. Every other shape is capped.
    pub cap_expiry_only: bool,
}

/// The window stored on the request and copied onto the ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWindow {
    pub duration_seconds: Option<i64>,
    pub valid_from: Option<OffsetDateTime>,
    pub valid_until: Option<OffsetDateTime>,
    pub timezone: Option<String>,
    pub schedule: Option<WeeklySchedule>,
}

impl ResolvedWindow {
    pub fn ticket_window(&self) -> TicketWindow {
        TicketWindow {
            valid_from: self.valid_from,
            valid_until: self.valid_until,
            schedule: self.schedule.clone(),
        }
    }
}

/// Normalises a request into the window that will be approved.
pub fn resolve_window(
    request: WindowRequest,
    limits: &WindowLimits,
) -> Result<ResolvedWindow, String> {
    let mut timezone = request
        .timezone
        .map(|zone| zone.trim().to_string())
        .filter(|zone| !zone.is_empty());
    if let Some(schedule) = &request.schedule {
        schedule.validate(limits.max_duration_seconds)?;
        if timezone.is_none() {
            timezone = Some(schedule.timezone.clone());
        }
    }
    if let Some(zone) = &timezone {
        known_timezone(zone)?;
    }

    let expiry_only = request.valid_until.is_some()
        && request.valid_from.is_none()
        && request.duration_seconds.is_none()
        && request.schedule.is_none();
    if expiry_only && !limits.cap_expiry_only {
        let Some(until) = request.valid_until else {
            return Err("end time is required".into());
        };
        if until <= limits.now {
            return Err("end time is already in the past".into());
        }
        return Ok(ResolvedWindow {
            duration_seconds: None,
            valid_from: None,
            valid_until: Some(until),
            timezone,
            schedule: None,
        });
    }

    if request.duration_seconds.is_some() && request.valid_until.is_some() {
        return Err("set a duration or an end time, not both".into());
    }

    let nothing = request.duration_seconds.is_none()
        && request.valid_from.is_none()
        && request.valid_until.is_none()
        && request.schedule.is_none();
    if nothing {
        return Ok(ResolvedWindow {
            duration_seconds: limits.max_duration_seconds,
            valid_from: None,
            valid_until: None,
            timezone,
            schedule: None,
        });
    }

    if (request.valid_from.is_some() || request.valid_until.is_some()) && timezone.is_none() {
        return Err("timezone is required when a start or end time is set".into());
    }

    let (duration_seconds, valid_until) = match (
        request.duration_seconds,
        request.valid_from,
        request.valid_until,
    ) {
        (Some(duration), Some(from), None) => {
            let until = from
                .checked_add(Duration::seconds(duration))
                .ok_or_else(|| "end time is out of range".to_string())?;
            (Some(duration), Some(until))
        }
        (Some(duration), None, None) => (Some(duration), None),
        (None, _, until) => (None, until),
        (Some(_), _, Some(_)) => {
            return Err("set a duration or an end time, not both".into());
        }
    };

    if request.schedule.is_some() && valid_until.is_none() && duration_seconds.is_none() {
        return Err("a recurring schedule needs an overall expiry".into());
    }
    if request.valid_from.is_some() && valid_until.is_none() && duration_seconds.is_none() {
        return Err("a start time needs an end time or a duration".into());
    }

    if let Some(duration) = duration_seconds
        && valid_until.is_none()
    {
        check_positive_duration(duration)?;
        let cap = if request.schedule.is_some() {
            Some(limits.max_schedule_length_seconds)
        } else {
            limits.max_duration_seconds
        };
        if let Some(max) = cap
            && duration > max
        {
            return Err(format!(
                "requested duration exceeds maximum of {max} seconds"
            ));
        }
    }

    if let Some(until) = valid_until {
        let span = usable_span(request.valid_from, until, limits.now)?;
        if request.schedule.is_some() {
            check_schedule_span(span, limits.max_schedule_length_seconds)?;
        } else {
            check_span_against_duration(span, limits.max_duration_seconds)?;
        }
    }

    Ok(ResolvedWindow {
        duration_seconds,
        valid_from: request.valid_from,
        valid_until,
        timezone,
        schedule: request.schedule,
    })
}

/// An approved request that was never activated. A fixed end wins; otherwise
/// the grace period runs from the approval.
pub fn approval_lapsed(
    valid_until: Option<OffsetDateTime>,
    resolved_at: Option<OffsetDateTime>,
    grace_seconds: i64,
    now: OffsetDateTime,
) -> bool {
    if let Some(until) = valid_until {
        return now > until;
    }
    let Some(resolved_at) = resolved_at else {
        return true;
    };
    let Some(deadline) = resolved_at.checked_add(Duration::seconds(grace_seconds)) else {
        return false;
    };
    now > deadline
}

fn known_timezone(name: &str) -> Result<chrono_tz::Tz, String> {
    if name.len() > 64 || name.chars().any(|c| c.is_control()) {
        return Err("timezone must be a canonical IANA name such as Europe/Berlin".into());
    }
    chrono_tz::Tz::from_str(name)
        .map_err(|_| "timezone must be a canonical IANA name such as Europe/Berlin".to_string())
}

fn parse_hhmm(value: &str) -> Result<NaiveTime, String> {
    let bytes = value.as_bytes();
    let well_formed = bytes.len() == 5
        && bytes.get(2) == Some(&b':')
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 2 || byte.is_ascii_digit());
    if !well_formed {
        return Err("time must be HH:MM".into());
    }
    NaiveTime::parse_from_str(value, "%H:%M").map_err(|_| "time must be HH:MM".to_string())
}

fn window_seconds(from: &str, to: &str) -> Result<i64, String> {
    let from = parse_hhmm(from)?;
    let to = parse_hhmm(to)?;
    if from == to {
        return Err("schedule start and end must differ".into());
    }
    let from_s = i64::from(from.num_seconds_from_midnight());
    let to_s = i64::from(to.num_seconds_from_midnight());
    Ok(if to_s > from_s {
        to_s - from_s
    } else {
        86_400 - from_s + to_s
    })
}

fn civil_time(timezone: &str, at: OffsetDateTime) -> Option<chrono::DateTime<chrono_tz::Tz>> {
    let tz = chrono_tz::Tz::from_str(timezone).ok()?;
    let utc = chrono::DateTime::from_timestamp(at.unix_timestamp(), at.nanosecond())?;
    Some(utc.with_timezone(&tz))
}

fn check_positive_duration(duration: i64) -> Result<(), String> {
    if duration <= 0 {
        return Err("duration must be a positive number".into());
    }
    if duration < MIN_TICKET_DURATION_SECONDS {
        return Err("minimum ticket duration is 60 seconds".into());
    }
    Ok(())
}

fn check_span_against_duration(span: i64, max_duration_seconds: Option<i64>) -> Result<(), String> {
    check_positive_duration(span)?;
    if let Some(max) = max_duration_seconds
        && span > max
    {
        return Err(format!(
            "requested duration exceeds maximum of {max} seconds"
        ));
    }
    Ok(())
}

fn check_schedule_span(span: i64, max_schedule_length_seconds: i64) -> Result<(), String> {
    check_positive_duration(span)?;
    if span > max_schedule_length_seconds {
        return Err(format!(
            "schedule runs longer than the maximum of {max_schedule_length_seconds} seconds"
        ));
    }
    Ok(())
}

/// Seconds the credential can actually be used: from the later of `valid_from`
/// and `now`, until `valid_until`.
fn usable_span(
    valid_from: Option<OffsetDateTime>,
    valid_until: OffsetDateTime,
    now: OffsetDateTime,
) -> Result<i64, String> {
    if let Some(from) = valid_from
        && valid_until <= from
    {
        return Err("end time must be after the start time".into());
    }
    if valid_until <= now {
        return Err("end time is already in the past".into());
    }
    let start = match valid_from {
        Some(from) if from > now => from,
        _ => now,
    };
    Ok((valid_until - start).whole_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> OffsetDateTime {
        let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(hour, min, sec)
            .unwrap();
        OffsetDateTime::from_unix_timestamp(naive.and_utc().timestamp()).unwrap()
    }

    fn zoned(
        tz: chrono_tz::Tz,
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        min: u32,
        sec: u32,
    ) -> OffsetDateTime {
        let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(hour, min, sec)
            .unwrap();
        let local = naive.and_local_timezone(tz).single().unwrap();
        OffsetDateTime::from_unix_timestamp(local.timestamp()).unwrap()
    }

    fn weekdays() -> Vec<ScheduleWeekday> {
        vec![
            ScheduleWeekday::Mon,
            ScheduleWeekday::Tue,
            ScheduleWeekday::Wed,
            ScheduleWeekday::Thu,
            ScheduleWeekday::Fri,
        ]
    }

    fn berlin_office() -> WeeklySchedule {
        WeeklySchedule {
            days: weekdays(),
            from: "09:30".into(),
            to: "18:00".into(),
            timezone: "Europe/Berlin".into(),
        }
    }

    fn limits(now: OffsetDateTime) -> WindowLimits {
        WindowLimits {
            max_duration_seconds: Some(8 * 3600),
            max_schedule_length_seconds: DEFAULT_MAX_SCHEDULE_LENGTH_SECONDS,
            now,
            cap_expiry_only: true,
        }
    }

    #[test]
    fn weekday_window_is_inclusive_at_the_start_and_exclusive_at_the_end() {
        let schedule = berlin_office();
        let tz = chrono_tz::Europe::Berlin;
        // 2026-03-02 is a Monday, before the spring-forward, so 09:30 is unambiguous.
        assert!(schedule.contains(zoned(tz, 2026, 3, 2, 9, 30, 0)));
        assert!(!schedule.contains(zoned(tz, 2026, 3, 2, 9, 29, 59)));
        assert!(schedule.contains(zoned(tz, 2026, 3, 2, 17, 59, 59)));
        assert!(!schedule.contains(zoned(tz, 2026, 3, 2, 18, 0, 0)));
        // Saturday.
        assert!(!schedule.contains(zoned(tz, 2026, 3, 7, 12, 0, 0)));
    }

    #[test]
    fn the_same_clock_time_in_another_zone_is_not_the_window() {
        let schedule = berlin_office();
        // 09:30 in New York is mid-afternoon in Berlin in March, but the
        // schedule is defined in Berlin. 09:30 Berlin is 03:30 in New York,
        // which is outside a New York business day — and 09:30 New York is
        // outside the Berlin window only if we wrongly used New York's clock.
        // 12:00 in New York is 18:00 in Berlin in March, which is the exclusive end.
        let new_york = zoned(chrono_tz::America::New_York, 2026, 3, 2, 12, 0, 0);
        assert!(!schedule.contains(new_york));
        assert!(schedule.contains(zoned(chrono_tz::Europe::Berlin, 2026, 3, 2, 12, 0, 0)));
    }

    #[test]
    fn spring_forward_gap_is_not_a_valid_local_time() {
        let schedule = WeeklySchedule {
            days: vec![ScheduleWeekday::Sun],
            from: "02:15".into(),
            to: "02:45".into(),
            timezone: "Europe/Berlin".into(),
        };
        // 2026-03-29: 02:00 CET jumps to 03:00 CEST. 01:30 UTC is 03:30 CEST.
        let during_gap_neighbour = utc(2026, 3, 29, 1, 30, 0);
        assert!(!schedule.contains(during_gap_neighbour));

        let around = WeeklySchedule {
            days: vec![ScheduleWeekday::Sun],
            from: "01:00".into(),
            to: "04:00".into(),
            timezone: "Europe/Berlin".into(),
        };
        // 00:30 UTC = 01:30 CET, still before the jump.
        assert!(around.contains(utc(2026, 3, 29, 0, 30, 0)));
        // 01:30 UTC = 03:30 CEST, after the jump.
        assert!(around.contains(utc(2026, 3, 29, 1, 30, 0)));
    }

    #[test]
    fn fall_back_fold_matches_both_occurrences() {
        let schedule = WeeklySchedule {
            days: vec![ScheduleWeekday::Sun],
            from: "02:15".into(),
            to: "02:45".into(),
            timezone: "Europe/Berlin".into(),
        };
        // 2026-10-25: 03:00 CEST falls back to 02:00 CET.
        // 00:30 UTC = 02:30 CEST (first time the clock shows 02:30).
        // 01:30 UTC = 02:30 CET (second time).
        assert!(schedule.contains(utc(2026, 10, 25, 0, 30, 0)));
        assert!(schedule.contains(utc(2026, 10, 25, 1, 30, 0)));
        // 03:30 CET is after the window.
        assert!(!schedule.contains(utc(2026, 10, 25, 2, 30, 0)));
    }

    #[test]
    fn overnight_window_uses_the_start_day() {
        let schedule = WeeklySchedule {
            days: vec![ScheduleWeekday::Mon],
            from: "22:00".into(),
            to: "06:00".into(),
            timezone: "UTC".into(),
        };
        // Monday 22:30 is inside; Tuesday 05:00 is the tail of Monday's window.
        assert!(schedule.contains(utc(2026, 3, 2, 22, 30, 0)));
        assert!(schedule.contains(utc(2026, 3, 3, 5, 0, 0)));
        assert!(!schedule.contains(utc(2026, 3, 3, 6, 0, 0)));
        // Sunday 23:00 is not Monday's window.
        assert!(!schedule.contains(utc(2026, 3, 1, 23, 0, 0)));
    }

    #[test]
    fn unknown_timezone_and_bad_clock_times_are_rejected() {
        let mut schedule = berlin_office();
        schedule.timezone = "Not/Azone".into();
        assert!(schedule.validate(None).is_err());
        assert!(!schedule.contains(utc(2026, 3, 2, 10, 0, 0)));

        schedule.timezone = "Europe/Berlin".into();
        schedule.from = "9:30".into();
        assert!(schedule.validate(None).is_err());
        schedule.from = "25:00".into();
        assert!(schedule.validate(None).is_err());
        schedule.from = "09:30".into();
        schedule.to = "09:30".into();
        assert!(schedule.validate(None).is_err());
    }

    #[test]
    fn occurrence_length_respects_the_ticket_duration_cap() {
        let schedule = berlin_office();
        // 09:30-18:00 is 8.5 hours.
        assert!(schedule.validate(Some(8 * 3600)).is_err());
        assert!(schedule.validate(Some(9 * 3600)).is_ok());
    }

    #[test]
    fn absolute_window_is_inclusive_and_a_weekly_filter_stacks() {
        let window = TicketWindow {
            valid_from: Some(utc(2026, 3, 2, 8, 30, 0)),
            valid_until: Some(utc(2026, 3, 2, 17, 0, 0)),
            schedule: Some(berlin_office()),
        };
        assert!(window.allows(utc(2026, 3, 2, 8, 30, 0)));
        assert!(!window.allows(utc(2026, 3, 2, 8, 29, 59)));
        // 16:00 UTC is 17:00 in Berlin, inside both the absolute range and the schedule.
        assert!(window.allows(utc(2026, 3, 2, 16, 0, 0)));
        assert!(!window.allows(utc(2026, 3, 2, 17, 0, 1)));
        // Inside the absolute range but Saturday is not a scheduled day.
        let saturday = TicketWindow {
            valid_from: Some(utc(2026, 3, 7, 0, 0, 0)),
            valid_until: Some(utc(2026, 3, 8, 0, 0, 0)),
            schedule: Some(berlin_office()),
        };
        assert!(!saturday.allows(utc(2026, 3, 7, 12, 0, 0)));
    }

    #[test]
    fn resolve_rejects_contradictory_and_oversized_windows() {
        let now = utc(2026, 3, 2, 8, 0, 0);
        let limits = limits(now);
        let both = resolve_window(
            WindowRequest {
                duration_seconds: Some(3600),
                valid_until: Some(utc(2026, 3, 2, 12, 0, 0)),
                timezone: Some("UTC".into()),
                ..WindowRequest::default()
            },
            &limits,
        );
        assert!(both.is_err());

        let too_long = resolve_window(
            WindowRequest {
                valid_from: Some(utc(2026, 3, 2, 9, 0, 0)),
                valid_until: Some(utc(2026, 3, 2, 18, 0, 0)),
                timezone: Some("UTC".into()),
                ..WindowRequest::default()
            },
            &limits,
        );
        assert!(too_long.unwrap_err().contains("maximum"));

        let start_plus_duration = resolve_window(
            WindowRequest {
                valid_from: Some(utc(2026, 3, 2, 9, 0, 0)),
                duration_seconds: Some(3600),
                timezone: Some("Europe/Berlin".into()),
                ..WindowRequest::default()
            },
            &limits,
        )
        .unwrap();
        assert_eq!(
            start_plus_duration.valid_until,
            Some(utc(2026, 3, 2, 10, 0, 0))
        );

        let missing_zone = resolve_window(
            WindowRequest {
                valid_from: Some(utc(2026, 3, 2, 9, 0, 0)),
                valid_until: Some(utc(2026, 3, 2, 12, 0, 0)),
                ..WindowRequest::default()
            },
            &limits,
        );
        assert!(missing_zone.is_err());
    }

    #[test]
    fn schedule_span_is_capped_separately_from_one_occurrence() {
        let now = utc(2026, 3, 2, 8, 0, 0);
        let mut limits = limits(now);
        limits.max_duration_seconds = Some(9 * 3600);
        limits.max_schedule_length_seconds = 2 * 24 * 3600;
        let schedule = berlin_office();
        let too_long = resolve_window(
            WindowRequest {
                valid_from: Some(now),
                valid_until: Some(utc(2026, 3, 6, 8, 0, 0)),
                schedule: Some(schedule.clone()),
                ..WindowRequest::default()
            },
            &limits,
        );
        assert!(too_long.unwrap_err().contains("schedule runs longer"));

        let ok = resolve_window(
            WindowRequest {
                valid_from: Some(now),
                duration_seconds: Some(24 * 3600),
                schedule: Some(schedule),
                ..WindowRequest::default()
            },
            &limits,
        )
        .unwrap();
        assert_eq!(ok.valid_until, Some(utc(2026, 3, 3, 8, 0, 0)));
        assert_eq!(ok.timezone.as_deref(), Some("Europe/Berlin"));
    }

    #[test]
    fn expiry_only_admin_tickets_stay_uncapped() {
        let now = utc(2026, 3, 2, 8, 0, 0);
        let mut limits = limits(now);
        limits.cap_expiry_only = false;
        let resolved = resolve_window(
            WindowRequest {
                valid_until: Some(utc(2026, 6, 2, 8, 0, 0)),
                ..WindowRequest::default()
            },
            &limits,
        )
        .unwrap();
        assert_eq!(resolved.valid_until, Some(utc(2026, 6, 2, 8, 0, 0)));
        assert!(resolved.valid_from.is_none());
    }

    #[test]
    fn unactivated_approval_lapses_at_the_window_or_the_grace_deadline() {
        let approved = utc(2026, 3, 2, 8, 0, 0);
        let until = utc(2026, 3, 2, 18, 0, 0);
        assert!(!approval_lapsed(Some(until), Some(approved), 86_400, until));
        assert!(approval_lapsed(
            Some(until),
            Some(approved),
            86_400,
            utc(2026, 3, 2, 18, 0, 1)
        ));
        assert!(!approval_lapsed(
            None,
            Some(approved),
            86_400,
            utc(2026, 3, 3, 8, 0, 0)
        ));
        assert!(approval_lapsed(
            None,
            Some(approved),
            86_400,
            utc(2026, 3, 3, 8, 0, 1)
        ));
        assert!(approval_lapsed(None, None, 86_400, approved));
    }
}
