//! Instant comparisons for timestamp columns.
//!
//! SQLite stores `time::OffsetDateTime` as RFC 3339 text. A bare `<` compares
//! that text, so `10:00-05:00` is already less than `10:00Z`, and `10:00+05:30`
//! stays greater than `10:00Z` after the real instant has passed. `unixepoch`
//! applies the offset. It returns NULL for SQL NULL and for text it cannot
//! parse (`+0530` without a colon, a bare integer). Those two are not the same:
//! a missing expiry stays open, and unreadable text is treated as already past.
//!
//! `unixepoch` truncates to whole seconds. An expiry in the same second as
//! `now` is not yet before `now`. Callers that need a stricter cut use the
//! in-memory `OffsetDateTime` check after the row is loaded.
//!
//! Postgres and MySQL compare real timestamps, so they keep `<` and `>`.

use std::sync::OnceLock;

use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{ActiveValue, DatabaseBackend};
use time::{OffsetDateTime, UtcOffset};

static BACKEND: OnceLock<DatabaseBackend> = OnceLock::new();

/// Remember the process database. Relation filters have no connection of
/// their own, and the live bastion is SQLite when this was never set.
pub fn remember_backend(backend: DatabaseBackend) {
    let _ = BACKEND.set(backend);
}

pub fn current_backend() -> DatabaseBackend {
    BACKEND.get().copied().unwrap_or(DatabaseBackend::Sqlite)
}

/// The same instant, written as UTC so the stored text ends in `Z`.
pub fn as_utc(instant: OffsetDateTime) -> OffsetDateTime {
    instant.to_offset(UtcOffset::UTC)
}

pub fn utc_option(
    value: ActiveValue<Option<OffsetDateTime>>,
) -> ActiveValue<Option<OffsetDateTime>> {
    match value {
        ActiveValue::Set(instant) => ActiveValue::Set(instant.map(as_utc)),
        other => other,
    }
}

pub fn utc_required(value: ActiveValue<OffsetDateTime>) -> ActiveValue<OffsetDateTime> {
    match value {
        ActiveValue::Set(instant) => ActiveValue::Set(as_utc(instant)),
        other => other,
    }
}

/// `column` is strictly before `instant`, or it is non-null text `unixepoch`
/// cannot parse.
pub fn instant_before(backend: DatabaseBackend, column: Expr, instant: OffsetDateTime) -> Expr {
    instant_cmp(backend, column, as_utc(instant), true)
}

/// `column` is strictly after `instant`. Unreadable text is not after anything,
/// so a retention or validity check does not keep it.
pub fn instant_after(backend: DatabaseBackend, column: Expr, instant: OffsetDateTime) -> Expr {
    instant_cmp(backend, column, as_utc(instant), false)
}

fn instant_cmp(
    backend: DatabaseBackend,
    column: Expr,
    instant: OffsetDateTime,
    before: bool,
) -> Expr {
    match backend {
        DatabaseBackend::Sqlite if before => Expr::cust_with_exprs(
            "((? IS NOT NULL AND unixepoch(?) IS NULL) OR unixepoch(?) < unixepoch(?))",
            [column.clone(), column.clone(), column, Expr::value(instant)],
        ),
        DatabaseBackend::Sqlite => Expr::cust_with_exprs(
            "(unixepoch(?) IS NOT NULL AND unixepoch(?) > unixepoch(?))",
            [column.clone(), column, Expr::value(instant)],
        ),
        _ if before => column.lt(instant),
        _ => column.gt(instant),
    }
}
