//! Absolute and weekly access windows for tickets.
//!
//! A weekly window is evaluated in civil time: `now` is converted into the
//! schedule's IANA timezone and compared to the day and clock time. That keeps
//! "09:30–18:00 Europe/Berlin" stable across DST. The end clock time is
//! exclusive; [`TicketAccess::expiry`] stays inclusive, matching tickets that
//! predate windows.
//!
//! A fall-back fold is two absolute instants with the same civil clock, so a
//! window that contains that clock matches both. A spring-forward gap is not
//! an instant, so a window that sits only in the gap matches nothing.
//!
//! An unknown timezone or a schedule that cannot be interpreted denies access.
//! A stored window is never treated as "always allowed" when its description
//! is broken.

use jiff::civil::Weekday;
#[cfg(test)]
use jiff::tz::AmbiguousZoned;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, Zoned};
use poem_openapi::Enum;
use sea_orm::FromJsonQueryResult;
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

/// Shown to the holder of a valid ticket that is outside its access window.
pub const OUTSIDE_ALLOWED_ACCESS_WINDOW: &str = "outside allowed access window";

/// Shortest ticket or daily window the self-service API accepts.
pub const MIN_TICKET_DURATION_SECONDS: i64 = 60;

/// How long an approved duration-only request stays activatable.
pub const DEFAULT_APPROVAL_GRACE_SECONDS: i64 = 86_400;

/// Longest grace the API accepts: 365 days. Larger values overflow `OffsetDateTime`.
pub const MAX_APPROVAL_GRACE_SECONDS: i64 = 365 * 24 * 60 * 60;

/// Default cap on how far a weekly schedule's overall expiry may sit from its start.
pub const DEFAULT_MAX_SCHEDULE_SPAN_SECONDS: i64 = 90 * 24 * 60 * 60;

const MAX_TIMEZONE_LEN: usize = 64;

/// Why a ticket credential may not be used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessDenial {
    /// `valid_from`, the weekly schedule, or the end of a windowed ticket.
    OutsideWindow,
    /// A duration-only ticket whose `expiry` has passed. No window was configured,
    /// so callers keep the pre-existing generic rejection.
    Expired,
}

impl AccessDenial {
    /// Text safe to show the holder of this ticket. `None` keeps the generic denial.
    pub const fn client_message(self) -> Option<&'static str> {
        match self {
            Self::OutsideWindow => Some(OUTSIDE_ALLOWED_ACCESS_WINDOW),
            Self::Expired => None,
        }
    }
}

/// Day of a weekly schedule. Stored and sent as a lowercase abbreviation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
pub enum ScheduleDay {
    #[serde(rename = "mon")]
    #[oai(rename = "mon")]
    Mon,
    #[serde(rename = "tue")]
    #[oai(rename = "tue")]
    Tue,
    #[serde(rename = "wed")]
    #[oai(rename = "wed")]
    Wed,
    #[serde(rename = "thu")]
    #[oai(rename = "thu")]
    Thu,
    #[serde(rename = "fri")]
    #[oai(rename = "fri")]
    Fri,
    #[serde(rename = "sat")]
    #[oai(rename = "sat")]
    Sat,
    #[serde(rename = "sun")]
    #[oai(rename = "sun")]
    Sun,
}

impl ScheduleDay {
    fn from_jiff(day: Weekday) -> Self {
        match day {
            Weekday::Monday => Self::Mon,
            Weekday::Tuesday => Self::Tue,
            Weekday::Wednesday => Self::Wed,
            Weekday::Thursday => Self::Thu,
            Weekday::Friday => Self::Fri,
            Weekday::Saturday => Self::Sat,
            Weekday::Sunday => Self::Sun,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mon => "Mon",
            Self::Tue => "Tue",
            Self::Wed => "Wed",
            Self::Thu => "Thu",
            Self::Fri => "Fri",
            Self::Sat => "Sat",
            Self::Sun => "Sun",
        }
    }
}

/// Weekly civil-time window. `end` is exclusive and must be later the same day.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, poem_openapi::Object, FromJsonQueryResult,
)]
#[oai(rename = "WeeklySchedule")]
pub struct WeeklySchedule {
    pub days: Vec<ScheduleDay>,
    /// `HH:MM`, 24-hour, local to [`Self::timezone`].
    pub start: String,
    /// `HH:MM`, 24-hour, exclusive, local to [`Self::timezone`].
    pub end: String,
    /// IANA timezone, for example `Europe/Berlin`.
    pub timezone: String,
}

impl WeeklySchedule {
    /// Normalizes clock times and rejects empty, overnight, or unknown-zone schedules.
    pub fn canonical(self) -> Result<Self, String> {
        if self.days.is_empty() {
            return Err("a weekly schedule needs at least one day".into());
        }
        if self.days.len() > 7 {
            return Err("a weekly schedule lists each day at most once".into());
        }
        let mut seen = Vec::with_capacity(self.days.len());
        for day in &self.days {
            if seen.contains(day) {
                return Err("a weekly schedule lists each day at most once".into());
            }
            seen.push(*day);
        }
        let start = parse_minute_of_day(&self.start)?;
        let end = parse_minute_of_day(&self.end)?;
        if end <= start {
            return Err(
                "a weekly window must end after it starts on the same day (overnight windows are not supported)".into(),
            );
        }
        let timezone = canonical_timezone(&self.timezone)?;
        Ok(Self {
            days: self.days,
            start: format_minute(start),
            end: format_minute(end),
            timezone,
        })
    }

    /// Length of one day's window, in seconds.
    pub fn daily_duration_seconds(&self) -> Result<i64, String> {
        let start = parse_minute_of_day(&self.start)?;
        let end = parse_minute_of_day(&self.end)?;
        if end <= start {
            return Err("weekly schedule clock range is invalid".into());
        }
        Ok(i64::from(end - start) * 60)
    }

    /// Whether `now` falls on a selected day and inside `[start, end)`.
    ///
    /// `now` is an absolute instant. Both instances of a fall-back hour share
    /// a civil clock, so both match. A spring-forward gap has no instant.
    pub fn contains_instant(&self, now: OffsetDateTime) -> Result<bool, String> {
        let zoned = zoned_instant(now, &self.timezone)?;
        let day = ScheduleDay::from_jiff(zoned.weekday());
        if !self.days.contains(&day) {
            return Ok(false);
        }
        let start = parse_minute_of_day(&self.start)?;
        let end = parse_minute_of_day(&self.end)?;
        if end <= start {
            return Err("weekly schedule clock range is invalid".into());
        }
        let minute = i32::from(zoned.hour()) * 60 + i32::from(zoned.minute());
        Ok(minute >= start && minute < end)
    }
}

/// The time constraints stored on a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketAccess {
    pub valid_from: Option<OffsetDateTime>,
    /// Inclusive overall end. For a duration-only ticket this is the only bound.
    pub expiry: Option<OffsetDateTime>,
    pub schedule: Option<WeeklySchedule>,
}

impl TicketAccess {
    /// A start time or a weekly schedule, as opposed to a plain expiry.
    pub const fn has_explicit_window(&self) -> bool {
        self.valid_from.is_some() || self.schedule.is_some()
    }

    pub fn denial(&self, now: OffsetDateTime) -> Option<AccessDenial> {
        if let Some(from) = self.valid_from
            && now < from
        {
            return Some(AccessDenial::OutsideWindow);
        }
        if let Some(schedule) = &self.schedule {
            match schedule.contains_instant(now) {
                Ok(true) => {}
                Ok(false) | Err(_) => return Some(AccessDenial::OutsideWindow),
            }
        }
        if let Some(expiry) = self.expiry
            && expiry < now
        {
            return Some(if self.has_explicit_window() {
                AccessDenial::OutsideWindow
            } else {
                AccessDenial::Expired
            });
        }
        None
    }
}

/// Who is asking, which decides whether a plain expiry is capped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPolicy {
    /// Every requested length is capped. A missing duration stays missing so the
    /// caller can substitute the configured maximum.
    SelfService,
    /// A plain expiry is left uncapped, as admin-issued tickets already were.
    /// A start time or a weekly schedule is capped.
    Admin,
}

#[derive(Debug, Clone, Copy)]
pub struct WindowLimits {
    pub max_duration_seconds: Option<i64>,
    pub max_schedule_span_seconds: Option<i64>,
}

/// What the API received, before it is normalized into absolute instants.
#[derive(Debug, Clone)]
pub struct AccessWindowInput {
    pub valid_from: Option<OffsetDateTime>,
    pub valid_until: Option<OffsetDateTime>,
    pub duration_seconds: Option<i64>,
    pub timezone: Option<String>,
    pub schedule: Option<WeeklySchedule>,
}

/// The window that will be stored and shown to the approver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWindow {
    pub valid_from: Option<OffsetDateTime>,
    pub valid_until: Option<OffsetDateTime>,
    /// Set for an activation-relative ticket, and for an absolute one-time
    /// window so the length can be displayed. Ignored at activation when
    /// [`Self::valid_until`] is set.
    pub duration_seconds: Option<i64>,
    pub timezone: Option<String>,
    pub schedule: Option<WeeklySchedule>,
}

impl ResolvedWindow {
    /// The clock starts when the user activates the ticket.
    pub const fn is_activation_relative(&self) -> bool {
        self.valid_from.is_none() && self.valid_until.is_none() && self.schedule.is_none()
    }

    pub fn access(&self) -> TicketAccess {
        TicketAccess {
            valid_from: self.valid_from,
            expiry: self.valid_until,
            schedule: self.schedule.clone(),
        }
    }
}

/// Normalizes a request into the window that will be stored.
///
/// `now` is the moment of the request. An absolute end in the past is rejected
/// so an approval cannot be minted for a window that has already closed.
pub fn resolve_access_window(
    input: AccessWindowInput,
    policy: WindowPolicy,
    limits: WindowLimits,
    now: OffsetDateTime,
) -> Result<ResolvedWindow, String> {
    let schedule = input.schedule.map(WeeklySchedule::canonical).transpose()?;
    let timezone = unify_timezone(input.timezone, schedule.as_ref())?;

    if schedule.is_some() && input.duration_seconds.is_some() {
        return Err(
            "a weekly schedule uses valid_until as its overall end, not duration_seconds".into(),
        );
    }
    if input.duration_seconds.is_some() && input.valid_until.is_some() {
        return Err("set duration_seconds or valid_until, not both".into());
    }
    if input.valid_from.is_some() && input.valid_until.is_none() && input.duration_seconds.is_none()
    {
        return Err("a start time needs valid_until or duration_seconds".into());
    }
    if input.valid_until.is_some()
        && input.valid_from.is_none()
        && input.duration_seconds.is_none()
        && schedule.is_none()
        && policy == WindowPolicy::SelfService
    {
        return Err("valid_until needs valid_from, or use duration_seconds".into());
    }

    let (valid_from, valid_until, duration_seconds) =
        materialize_bounds(input.valid_from, input.valid_until, input.duration_seconds)?;

    // A plain admin expiry may already be in the past: that ticket is simply
    // expired, which is how admin-issued tickets behaved before windows.
    let plain_admin_expiry =
        policy == WindowPolicy::Admin && valid_from.is_none() && schedule.is_none();
    if let Some(until) = valid_until
        && until < now
        && !plain_admin_expiry
    {
        return Err("the access window has already ended".into());
    }
    if let Some(from) = valid_from
        && let Some(until) = valid_until
        && until <= from
    {
        return Err("valid_until must be after valid_from".into());
    }

    // A timezone with no end would be stored on an unbounded ticket. The admin
    // form can drop a blank or nonexistent civil time and still send the zone.
    if timezone.is_some()
        && valid_until.is_none()
        && schedule.is_none()
        && duration_seconds.is_none()
    {
        return Err(
            "a timezone needs an end time (valid_until); refusing an unbounded ticket".into(),
        );
    }

    let windowed = valid_from.is_some() || schedule.is_some();
    if policy == WindowPolicy::SelfService && windowed && timezone.is_none() {
        return Err("timezone is required when a window or schedule is set".into());
    }

    if let Some(duration) = duration_seconds
        && valid_until.is_none()
    {
        check_duration("duration", duration, limits.max_duration_seconds)?;
    }

    // A pair of bounds is a one-time window. A plain admin expiry has no start
    // and is not capped.
    if let (Some(from), Some(until)) = (valid_from, valid_until)
        && schedule.is_none()
    {
        check_duration(
            "window",
            span_seconds(from, until)?,
            limits.max_duration_seconds,
        )?;
    }

    if let Some(schedule) = &schedule {
        let Some(until) = valid_until else {
            return Err("a weekly schedule needs an overall end time (valid_until)".into());
        };
        check_duration(
            "daily window",
            schedule.daily_duration_seconds()?,
            limits.max_duration_seconds,
        )?;
        let span_start = valid_from.unwrap_or(now);
        check_duration(
            "schedule",
            span_seconds(span_start, until)?,
            limits.max_schedule_span_seconds,
        )?;
    }

    Ok(ResolvedWindow {
        valid_from,
        valid_until,
        duration_seconds,
        timezone,
        schedule,
    })
}

/// Re-applies the caps at activation, when policy may have been tightened.
pub fn recheck_resolved_window(
    window: &ResolvedWindow,
    limits: WindowLimits,
    now: OffsetDateTime,
) -> Result<(), String> {
    if let Some(until) = window.valid_until
        && until < now
    {
        return Err("the access window has ended".into());
    }
    if let Some(schedule) = &window.schedule {
        check_duration(
            "daily window",
            schedule.daily_duration_seconds()?,
            limits.max_duration_seconds,
        )?;
        if let Some(until) = window.valid_until {
            let span_start = window.valid_from.unwrap_or(now);
            check_duration(
                "schedule",
                span_seconds(span_start, until)?,
                limits.max_schedule_span_seconds,
            )?;
        }
    } else if let (Some(from), Some(until)) = (window.valid_from, window.valid_until) {
        check_duration(
            "window",
            span_seconds(from, until)?,
            limits.max_duration_seconds,
        )?;
    }
    Ok(())
}

type WindowBounds = (Option<OffsetDateTime>, Option<OffsetDateTime>, Option<i64>);

fn materialize_bounds(
    valid_from: Option<OffsetDateTime>,
    valid_until: Option<OffsetDateTime>,
    duration_seconds: Option<i64>,
) -> Result<WindowBounds, String> {
    match (valid_from, valid_until, duration_seconds) {
        (Some(from), None, Some(duration)) => {
            check_duration("duration", duration, None)?;
            let until = from
                .checked_add(Duration::seconds(duration))
                .ok_or_else(|| "window end is out of range".to_string())?;
            Ok((Some(from), Some(until), Some(duration)))
        }
        (from, until, duration) => Ok((from, until, duration)),
    }
}

fn unify_timezone(
    timezone: Option<String>,
    schedule: Option<&WeeklySchedule>,
) -> Result<Option<String>, String> {
    let given = timezone.as_deref().map(canonical_timezone).transpose()?;
    let schedule_zone = schedule
        .map(|schedule| canonical_timezone(&schedule.timezone))
        .transpose()?;
    match (given, schedule_zone) {
        (Some(given), Some(schedule)) if given != schedule => {
            Err("timezone does not match the schedule timezone".into())
        }
        (Some(given), _) => Ok(Some(given)),
        (None, Some(schedule)) => Ok(Some(schedule)),
        (None, None) => Ok(None),
    }
}

/// A browser-usable IANA name. `Factory` and `Etc/Unknown` are in the tzdb but
/// `Intl.DateTimeFormat` rejects them, which would crash the approval screen.
fn canonical_timezone(name: &str) -> Result<String, String> {
    if name.is_empty() || name.chars().count() > MAX_TIMEZONE_LEN {
        return Err("timezone must be an IANA name such as Europe/Berlin".into());
    }
    let zone = TimeZone::get(name).map_err(|_| format!("unknown timezone {name}"))?;
    let Some(iana) = zone.iana_name() else {
        return Err(format!("unknown timezone {name}"));
    };
    if iana == "Factory" {
        return Err(format!("unknown timezone {name}"));
    }
    Ok(iana.to_string())
}

fn check_duration(what: &str, seconds: i64, max: Option<i64>) -> Result<(), String> {
    if seconds < MIN_TICKET_DURATION_SECONDS {
        return Err(format!(
            "{what} must be at least {MIN_TICKET_DURATION_SECONDS} seconds"
        ));
    }
    if let Some(max) = max
        && seconds > max
    {
        return Err(format!("{what} exceeds maximum of {max} seconds"));
    }
    Ok(())
}

fn span_seconds(from: OffsetDateTime, until: OffsetDateTime) -> Result<i64, String> {
    let seconds = (until - from).whole_seconds();
    if seconds <= 0 {
        return Err("window end must be after its start".into());
    }
    Ok(seconds)
}

fn parse_minute_of_day(value: &str) -> Result<i32, String> {
    let Some((hour, minute)) = value.split_once(':') else {
        return Err("clock times must be HH:MM".into());
    };
    if minute.len() != 2
        || hour.is_empty()
        || hour.len() > 2
        || !hour.chars().all(|c| c.is_ascii_digit())
        || !minute.chars().all(|c| c.is_ascii_digit())
    {
        return Err("clock times must be HH:MM".into());
    }
    let Ok(hour) = hour.parse::<i32>() else {
        return Err("clock times must be HH:MM".into());
    };
    let Ok(minute) = minute.parse::<i32>() else {
        return Err("clock times must be HH:MM".into());
    };
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return Err("clock times must be HH:MM".into());
    }
    Ok(hour * 60 + minute)
}

fn format_minute(minute: i32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn zoned_instant(now: OffsetDateTime, timezone: &str) -> Result<Zoned, String> {
    let zone = TimeZone::get(timezone).map_err(|_| format!("unknown timezone {timezone}"))?;
    let timestamp = Timestamp::from_second(now.unix_timestamp())
        .and_then(|timestamp| {
            timestamp.checked_add(SignedDuration::from_nanos(i64::from(now.nanosecond())))
        })
        .map_err(|_| "timestamp is out of range".to_string())?;
    Ok(timestamp.to_zoned(zone))
}

/// Both civil times that a fall-back hour maps to, earlier offset first.
#[cfg(test)]
fn ambiguous_pair(timezone: &str, civil: &str) -> Result<(OffsetDateTime, OffsetDateTime), String> {
    let zone = TimeZone::get(timezone).map_err(|_| format!("unknown timezone {timezone}"))?;
    let parsed: jiff::civil::DateTime = civil
        .parse()
        .map_err(|_| format!("could not parse civil time {civil}"))?;
    let ambiguous = zone.to_ambiguous_zoned(parsed);
    let earlier = ambiguous_offset(ambiguous.clone(), true)?;
    let later = ambiguous_offset(ambiguous, false)?;
    Ok((earlier, later))
}

#[cfg(test)]
fn ambiguous_offset(ambiguous: AmbiguousZoned, earlier: bool) -> Result<OffsetDateTime, String> {
    let zoned = if earlier {
        ambiguous.earlier()
    } else {
        ambiguous.later()
    }
    .map_err(|_| "civil time is not ambiguous".to_string())?;
    offset_from_zoned(&zoned)
}

#[cfg(test)]
fn offset_from_zoned(zoned: &Zoned) -> Result<OffsetDateTime, String> {
    let timestamp = zoned.timestamp();
    OffsetDateTime::from_unix_timestamp(timestamp.as_second())
        .map(|instant| instant + Duration::nanoseconds(i64::from(timestamp.subsec_nanosecond())))
        .map_err(|_| "timestamp is out of range".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weekday() -> WeeklySchedule {
        WeeklySchedule {
            days: vec![
                ScheduleDay::Mon,
                ScheduleDay::Tue,
                ScheduleDay::Wed,
                ScheduleDay::Thu,
                ScheduleDay::Fri,
            ],
            start: "09:30".into(),
            end: "18:00".into(),
            timezone: "Europe/Berlin".into(),
        }
    }

    fn at(civil: &str, timezone: &str) -> OffsetDateTime {
        let zoned: Zoned = format!("{civil}[{timezone}]").parse().unwrap();
        offset_from_zoned(&zoned).unwrap()
    }

    fn limits(max_duration: Option<i64>, max_span: Option<i64>) -> WindowLimits {
        WindowLimits {
            max_duration_seconds: max_duration,
            max_schedule_span_seconds: max_span,
        }
    }

    #[test]
    fn berlin_weekday_window_respects_winter_and_summer_offsets() {
        let schedule = weekday().canonical().unwrap();
        // Monday 12 Jan 2026 is CET (UTC+1). Monday 13 Jul 2026 is CEST (UTC+2).
        assert!(
            !(schedule
                .contains_instant(at("2026-01-12T09:29:59", "Europe/Berlin"))
                .unwrap())
        );
        assert!(
            schedule
                .contains_instant(at("2026-01-12T09:30:00", "Europe/Berlin"))
                .unwrap()
        );
        assert!(
            schedule
                .contains_instant(at("2026-01-12T17:59:59", "Europe/Berlin"))
                .unwrap()
        );
        assert!(
            !(schedule
                .contains_instant(at("2026-01-12T18:00:00", "Europe/Berlin"))
                .unwrap())
        );
        // Monday 13 Jul 2026 is CEST (UTC+2): the same civil window, two hours earlier in UTC.
        assert!(
            !(schedule
                .contains_instant(at("2026-07-13T09:29:59", "Europe/Berlin"))
                .unwrap())
        );
        assert!(
            schedule
                .contains_instant(at("2026-07-13T09:30:00", "Europe/Berlin"))
                .unwrap()
        );
        assert!(
            !(schedule
                .contains_instant(at("2026-07-13T18:00:00", "Europe/Berlin"))
                .unwrap())
        );
        let winter_open = at("2026-01-12T09:30:00", "Europe/Berlin");
        let summer_open = at("2026-07-13T09:30:00", "Europe/Berlin");
        assert_ne!(
            winter_open.hour(),
            summer_open.hour(),
            "UTC hour of 09:30 local differs across DST"
        );
    }

    #[test]
    fn sunday_is_outside_a_weekday_schedule() {
        let schedule = weekday().canonical().unwrap();
        assert!(
            !(schedule
                .contains_instant(at("2026-01-11T12:00:00", "Europe/Berlin"))
                .unwrap())
        );
    }

    #[test]
    fn spring_forward_gap_uses_civil_time_that_exists() {
        // 2026-03-29 Europe/Berlin springs 02:00 CET forward to 03:00 CEST.
        // Sunday is not a weekday; use a window that includes the transition.
        let schedule = WeeklySchedule {
            days: vec![ScheduleDay::Sun],
            start: "01:00".into(),
            end: "04:00".into(),
            timezone: "Europe/Berlin".into(),
        }
        .canonical()
        .unwrap();
        assert!(
            schedule
                .contains_instant(at("2026-03-29T01:30:00", "Europe/Berlin"))
                .unwrap()
        );
        // 03:30 CEST exists (the clock jumped over 02:30) and is inside 01:00–04:00.
        assert!(
            schedule
                .contains_instant(at("2026-03-29T03:30:00", "Europe/Berlin"))
                .unwrap()
        );
        assert!(
            !(schedule
                .contains_instant(at("2026-03-29T04:00:00", "Europe/Berlin"))
                .unwrap())
        );
    }

    #[test]
    fn fall_back_counts_both_occurrences_as_inside_civil_hours() {
        // 2026-10-25 02:30 Europe/Berlin happens twice.
        let schedule = WeeklySchedule {
            days: vec![ScheduleDay::Sun],
            start: "01:30".into(),
            end: "03:30".into(),
            timezone: "Europe/Berlin".into(),
        }
        .canonical()
        .unwrap();
        let (earlier, later) = ambiguous_pair("Europe/Berlin", "2026-10-25T02:30:00").unwrap();
        assert!(earlier < later);
        assert!(schedule.contains_instant(earlier).unwrap());
        assert!(schedule.contains_instant(later).unwrap());
        assert!(
            !(schedule
                .contains_instant(at("2026-10-25T03:30:00", "Europe/Berlin"))
                .unwrap())
        );
        assert!(
            !(schedule
                .contains_instant(at("2026-10-25T01:29:59", "Europe/Berlin"))
                .unwrap())
        );
    }

    #[test]
    fn fall_back_hour_matches_both_instances_of_that_civil_time() {
        // 2026-10-25 Europe/Berlin: 03:00 CEST falls back to 02:00 CET.
        // 00:30 UTC is the first 02:30 (CEST). 01:30 UTC is the second (CET).
        let schedule = WeeklySchedule {
            days: vec![ScheduleDay::Sun],
            start: "02:15".into(),
            end: "02:45".into(),
            timezone: "Europe/Berlin".into(),
        }
        .canonical()
        .unwrap();
        let first = at("2026-10-25T00:30:00", "UTC");
        let second = at("2026-10-25T01:30:00", "UTC");
        assert_eq!(second - first, Duration::hours(1));
        assert!(schedule.contains_instant(first).unwrap());
        assert!(schedule.contains_instant(second).unwrap());
        // 03:30 CET is after the window, on the offset that follows the fold.
        assert!(
            !(schedule
                .contains_instant(at("2026-10-25T02:30:00", "UTC"))
                .unwrap())
        );
        // A window that ends when the repeated hour starts matches neither instance.
        let before = WeeklySchedule {
            days: vec![ScheduleDay::Sun],
            start: "01:00".into(),
            end: "02:00".into(),
            timezone: "Europe/Berlin".into(),
        }
        .canonical()
        .unwrap();
        assert!(!before.contains_instant(first).unwrap());
        assert!(!before.contains_instant(second).unwrap());
    }

    #[test]
    fn spring_forward_gap_is_not_inside_the_window() {
        // 2026-03-29 Europe/Berlin: 02:00 CET jumps to 03:00 CEST.
        // 02:15–02:45 never occurs, so neither neighbor of the gap is inside.
        let gap_only = WeeklySchedule {
            days: vec![ScheduleDay::Sun],
            start: "02:15".into(),
            end: "02:45".into(),
            timezone: "Europe/Berlin".into(),
        }
        .canonical()
        .unwrap();
        let before_jump = at("2026-03-29T00:30:00", "UTC"); // 01:30 CET
        let after_jump = at("2026-03-29T01:30:00", "UTC"); // 03:30 CEST
        assert!(!gap_only.contains_instant(before_jump).unwrap());
        assert!(!gap_only.contains_instant(after_jump).unwrap());

        let around = WeeklySchedule {
            days: vec![ScheduleDay::Sun],
            start: "01:00".into(),
            end: "04:00".into(),
            timezone: "Europe/Berlin".into(),
        }
        .canonical()
        .unwrap();
        assert!(around.contains_instant(before_jump).unwrap());
        assert!(around.contains_instant(after_jump).unwrap());
    }

    #[test]
    fn absolute_window_is_inclusive_at_both_ends() {
        let from = at("2026-03-02T09:30:00", "UTC");
        let until = at("2026-03-02T18:00:00", "UTC");
        let access = TicketAccess {
            valid_from: Some(from),
            expiry: Some(until),
            schedule: None,
        };
        assert_eq!(
            access.denial(from - Duration::nanoseconds(1)),
            Some(AccessDenial::OutsideWindow)
        );
        assert_eq!(access.denial(from), None);
        assert_eq!(access.denial(until), None);
        assert_eq!(
            access.denial(until + Duration::nanoseconds(1)),
            Some(AccessDenial::OutsideWindow)
        );
        assert_eq!(
            access
                .denial(until + Duration::nanoseconds(1))
                .and_then(AccessDenial::client_message),
            Some(OUTSIDE_ALLOWED_ACCESS_WINDOW)
        );
    }

    #[test]
    fn plain_expiry_stays_a_generic_denial() {
        let expiry = at("2026-03-02T18:00:00", "UTC");
        let access = TicketAccess {
            valid_from: None,
            expiry: Some(expiry),
            schedule: None,
        };
        assert_eq!(access.denial(expiry), None);
        assert_eq!(
            access.denial(expiry + Duration::seconds(1)),
            Some(AccessDenial::Expired)
        );
        assert_eq!(
            access
                .denial(expiry + Duration::seconds(1))
                .and_then(AccessDenial::client_message),
            None
        );
    }

    #[test]
    fn schedule_and_overall_expiry_both_bind() {
        let schedule = weekday().canonical().unwrap();
        let access = TicketAccess {
            valid_from: None,
            expiry: Some(at("2026-01-12T12:00:00", "Europe/Berlin")),
            schedule: Some(schedule),
        };
        // Monday morning, but the overall expiry is noon local and this instant is later.
        assert_eq!(
            access.denial(at("2026-01-12T16:00:00", "Europe/Berlin")),
            Some(AccessDenial::OutsideWindow)
        );
        // Inside the day and before the overall expiry.
        assert_eq!(
            access.denial(at("2026-01-12T10:00:00", "Europe/Berlin")),
            None
        );
    }

    #[test]
    fn broken_timezone_fails_closed() {
        let schedule = WeeklySchedule {
            days: vec![ScheduleDay::Mon],
            start: "09:00".into(),
            end: "17:00".into(),
            timezone: "Not/AZone".into(),
        };
        let access = TicketAccess {
            valid_from: None,
            expiry: None,
            schedule: Some(schedule),
        };
        assert_eq!(
            access.denial(at("2026-01-12T12:00:00", "UTC")),
            Some(AccessDenial::OutsideWindow)
        );
    }

    #[test]
    fn factory_and_unknown_zones_are_rejected() {
        for name in ["Factory", "factory", "Etc/Unknown"] {
            let error = resolve_access_window(
                AccessWindowInput {
                    valid_from: None,
                    valid_until: Some(at("2026-06-01T00:00:00", "UTC")),
                    duration_seconds: None,
                    timezone: Some(name.into()),
                    schedule: None,
                },
                WindowPolicy::Admin,
                limits(None, None),
                at("2026-03-01T00:00:00", "UTC"),
            )
            .unwrap_err();
            assert!(error.contains("unknown timezone"), "{name}: {error}");
        }
        let resolved = resolve_access_window(
            AccessWindowInput {
                valid_from: None,
                valid_until: Some(at("2026-06-01T00:00:00", "UTC")),
                duration_seconds: None,
                timezone: Some("europe/berlin".into()),
                schedule: None,
            },
            WindowPolicy::Admin,
            limits(None, None),
            at("2026-03-01T00:00:00", "UTC"),
        )
        .unwrap();
        assert_eq!(resolved.timezone.as_deref(), Some("Europe/Berlin"));
    }

    #[test]
    fn a_timezone_without_an_end_is_not_an_unbounded_ticket() {
        let error = resolve_access_window(
            AccessWindowInput {
                valid_from: None,
                valid_until: None,
                duration_seconds: None,
                timezone: Some("Europe/Berlin".into()),
                schedule: None,
            },
            WindowPolicy::Admin,
            limits(None, None),
            at("2026-03-01T00:00:00", "UTC"),
        )
        .unwrap_err();
        assert!(error.contains("refusing an unbounded ticket"));
    }

    #[test]
    fn rejects_overnight_and_unknown_zones() {
        let overnight = WeeklySchedule {
            days: vec![ScheduleDay::Mon],
            start: "22:00".into(),
            end: "06:00".into(),
            timezone: "UTC".into(),
        };
        assert!(overnight.canonical().is_err());
        let unknown = WeeklySchedule {
            days: vec![ScheduleDay::Mon],
            start: "09:00".into(),
            end: "17:00".into(),
            timezone: "Not/ARealZone".into(),
        };
        assert!(
            unknown
                .canonical()
                .unwrap_err()
                .contains("unknown timezone")
        );
    }

    #[test]
    fn self_service_start_plus_duration_becomes_an_absolute_window() {
        let from = at("2026-04-01T09:00:00", "UTC");
        let resolved = resolve_access_window(
            AccessWindowInput {
                valid_from: Some(from),
                valid_until: None,
                duration_seconds: Some(3600),
                timezone: Some("UTC".into()),
                schedule: None,
            },
            WindowPolicy::SelfService,
            limits(Some(7200), None),
            at("2026-03-01T00:00:00", "UTC"),
        )
        .unwrap();
        assert_eq!(resolved.valid_from, Some(from));
        assert_eq!(resolved.valid_until, Some(from + Duration::hours(1)));
        assert!(!resolved.is_activation_relative());
    }

    #[test]
    fn self_service_window_is_capped_by_max_duration() {
        let error = resolve_access_window(
            AccessWindowInput {
                valid_from: Some(at("2026-04-01T09:00:00", "UTC")),
                valid_until: Some(at("2026-04-01T18:00:00", "UTC")),
                duration_seconds: None,
                timezone: Some("UTC".into()),
                schedule: None,
            },
            WindowPolicy::SelfService,
            limits(Some(3600), None),
            at("2026-03-01T00:00:00", "UTC"),
        )
        .unwrap_err();
        assert!(error.contains("exceeds maximum"));
    }

    #[test]
    fn admin_plain_expiry_is_not_capped() {
        let expiry = at("2027-01-01T00:00:00", "UTC");
        let resolved = resolve_access_window(
            AccessWindowInput {
                valid_from: None,
                valid_until: Some(expiry),
                duration_seconds: None,
                timezone: None,
                schedule: None,
            },
            WindowPolicy::Admin,
            limits(Some(60), Some(60)),
            at("2026-03-01T00:00:00", "UTC"),
        )
        .unwrap();
        assert_eq!(resolved.valid_until, Some(expiry));
        assert!(resolved.schedule.is_none());
    }

    #[test]
    fn schedule_span_is_capped_separately_from_the_daily_window() {
        let error = resolve_access_window(
            AccessWindowInput {
                valid_from: None,
                valid_until: Some(at("2026-06-01T00:00:00", "UTC")),
                duration_seconds: None,
                timezone: None,
                schedule: Some(weekday()),
            },
            WindowPolicy::SelfService,
            limits(Some(10 * 3600), Some(24 * 3600)),
            at("2026-03-01T00:00:00", "UTC"),
        )
        .unwrap_err();
        assert!(error.contains("schedule exceeds maximum"));
    }

    #[test]
    fn ambiguous_combinations_are_rejected() {
        let now = at("2026-03-01T00:00:00", "UTC");
        let both = resolve_access_window(
            AccessWindowInput {
                valid_from: None,
                valid_until: Some(at("2026-04-01T00:00:00", "UTC")),
                duration_seconds: Some(3600),
                timezone: Some("UTC".into()),
                schedule: None,
            },
            WindowPolicy::SelfService,
            limits(None, None),
            now,
        );
        assert!(both.unwrap_err().contains("not both"));
    }

    #[test]
    fn recheck_refuses_a_window_longer_than_the_current_caps() {
        let now = at("2026-04-01T08:00:00", "UTC");
        let window = ResolvedWindow {
            valid_from: Some(at("2026-04-01T09:00:00", "UTC")),
            valid_until: Some(at("2026-04-01T12:00:00", "UTC")),
            duration_seconds: Some(3 * 3600),
            timezone: Some("UTC".into()),
            schedule: None,
        };
        assert!(recheck_resolved_window(&window, limits(Some(8 * 3600), None), now).is_ok());
        let tightened =
            recheck_resolved_window(&window, limits(Some(3600), None), now).unwrap_err();
        assert!(tightened.contains("exceeds maximum"), "{tightened}");

        let ended = ResolvedWindow {
            valid_until: Some(now - Duration::seconds(1)),
            ..window
        };
        assert!(
            recheck_resolved_window(&ended, limits(Some(8 * 3600), None), now)
                .unwrap_err()
                .contains("ended")
        );

        // 09:30–18:00 is 8.5 hours, over an 8 hour daily cap.
        let long_day = ResolvedWindow {
            valid_from: Some(now),
            valid_until: Some(at("2026-04-08T08:00:00", "UTC")),
            duration_seconds: None,
            timezone: Some("Europe/Berlin".into()),
            schedule: Some(weekday().canonical().unwrap()),
        };
        let daily =
            recheck_resolved_window(&long_day, limits(Some(8 * 3600), Some(90 * 24 * 3600)), now)
                .unwrap_err();
        assert!(daily.contains("daily window"), "{daily}");

        let mut short_day = weekday();
        short_day.start = "09:00".into();
        short_day.end = "11:00".into();
        short_day.timezone = "UTC".into();
        let short_day = short_day.canonical().unwrap();
        let span = ResolvedWindow {
            valid_from: Some(now),
            valid_until: Some(now + Duration::days(7)),
            duration_seconds: None,
            timezone: Some("UTC".into()),
            schedule: Some(short_day),
        };
        assert!(
            recheck_resolved_window(&span, limits(Some(8 * 3600), Some(14 * 24 * 3600)), now)
                .is_ok()
        );
        let span_error =
            recheck_resolved_window(&span, limits(Some(8 * 3600), Some(24 * 3600)), now)
                .unwrap_err();
        assert!(span_error.contains("schedule exceeds"), "{span_error}");
    }

    #[test]
    fn fixed_offset_zone_names_are_accepted() {
        let resolved = resolve_access_window(
            AccessWindowInput {
                valid_from: Some(at("2026-04-01T10:00:00", "UTC")),
                valid_until: Some(at("2026-04-01T12:00:00", "UTC")),
                duration_seconds: None,
                timezone: Some("Etc/GMT-5".into()),
                schedule: None,
            },
            WindowPolicy::Admin,
            limits(Some(8 * 3600), None),
            at("2026-04-01T08:00:00", "UTC"),
        )
        .unwrap();
        assert_eq!(resolved.timezone.as_deref(), Some("Etc/GMT-5"));
    }
}
