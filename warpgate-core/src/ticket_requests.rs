use std::sync::Arc;

use anyhow::anyhow;
use sea_orm::ActiveValue::Set;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder,
};
use time::{Duration, OffsetDateTime};
use tracing::*;
use uuid::Uuid;
use warpgate_common::helpers::hash::{generate_ticket_secret, hash_secret};
use warpgate_common::{
    AccessWindowInput, ResolvedWindow, Secret, TargetId, UserId, WarpgateError, WeeklySchedule,
    WindowLimits, WindowPolicy, recheck_resolved_window, resolve_access_window,
};
use warpgate_db_entities::Ticket::TicketOrigin;
use warpgate_db_entities::TicketRequest::TicketRequestStatus;
use warpgate_db_entities::{Parameters, Target, Ticket, TicketRequest, begin_write};

use crate::logging::AuditEvent;
use crate::{ConfigProvider, ConfigProviderEnum};

pub struct TicketRequestResult {
    pub request: TicketRequest::Model,
    pub target: Target::Model,
    pub auto_approved_secret: Option<Secret<String>>,
}

pub struct ActivatedTicket {
    pub request: TicketRequest::Model,
    pub target: Target::Model,
    pub secret: Secret<String>,
}

pub struct CreateTicketRequestParams {
    pub user_id: UserId,
    pub username: String,
    pub target_name: String,
    pub duration_seconds: Option<i64>,
    pub valid_from: Option<OffsetDateTime>,
    pub valid_until: Option<OffsetDateTime>,
    pub timezone: Option<String>,
    pub schedule: Option<WeeklySchedule>,
    pub description: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CreateTicketRequestError {
    #[error("{0}")]
    InvalidInput(String),
    #[error(transparent)]
    Internal(#[from] WarpgateError),
}

impl From<sea_orm::DbErr> for CreateTicketRequestError {
    fn from(e: sea_orm::DbErr) -> Self {
        Self::Internal(e.into())
    }
}

pub async fn create_ticket_request(
    db: &sea_orm::DatabaseConnection,
    config_provider: &Arc<ConfigProviderEnum>,
    params: CreateTicketRequestParams,
) -> Result<TicketRequestResult, CreateTicketRequestError> {
    let db_conn = db;

    let policy = Parameters::Entity::get(db_conn).await?;

    if !policy.ticket_self_service_enabled {
        return Err(CreateTicketRequestError::InvalidInput(
            "Self-service tickets are not enabled".into(),
        ));
    }

    let target = Target::Entity::find()
        .filter(Target::Column::Name.eq(&params.target_name))
        .one(db_conn)
        .await?;

    let Some(target) = target else {
        return Err(CreateTicketRequestError::InvalidInput(
            "Target not found".into(),
        ));
    };

    let has_access = config_provider
        .authorize_target_by_id(params.user_id, target.id)
        .await?;

    // Return generic "not found" to avoid revealing target existence to unauthorized users
    if !policy.ticket_request_show_all_targets && !has_access {
        return Err(CreateTicketRequestError::InvalidInput(
            "Target not found".into(),
        ));
    }

    if target.ticket_requests_disabled {
        return Err(CreateTicketRequestError::InvalidInput(
            "Ticket requests are not allowed for this target".into(),
        ));
    }

    if policy.ticket_require_description && params.description.trim().is_empty() {
        return Err(CreateTicketRequestError::InvalidInput(
            "A description is required for ticket requests".into(),
        ));
    }

    if params.description.chars().count() > 2000 {
        return Err(CreateTicketRequestError::InvalidInput(
            "Description must be 2000 characters or fewer".into(),
        ));
    }

    let max_duration = target
        .ticket_max_duration_seconds
        .or(policy.ticket_max_duration_seconds);
    let mut window = resolve_access_window(
        AccessWindowInput {
            valid_from: params.valid_from,
            valid_until: params.valid_until,
            duration_seconds: params.duration_seconds,
            timezone: params.timezone,
            schedule: params.schedule,
        },
        WindowPolicy::SelfService,
        WindowLimits {
            max_duration_seconds: max_duration,
            max_schedule_span_seconds: policy.ticket_max_schedule_span_seconds,
        },
        OffsetDateTime::now_utc(),
    )
    .map_err(CreateTicketRequestError::InvalidInput)?;
    // A request that names no window still gets the configured maximum, and the
    // clock starts at activation. An absolute window keeps the instants the
    // approver will see.
    if window.is_activation_relative() && window.duration_seconds.is_none() {
        window.duration_seconds = max_duration;
    }

    // Uses are always admin-controlled (target-level or global policy), not user-specified
    let effective_uses = target.ticket_max_uses.or(policy.ticket_max_uses);

    let db_conn = db;

    let existing_pending = TicketRequest::Entity::find()
        .filter(TicketRequest::Column::UserId.eq(params.user_id))
        .filter(TicketRequest::Column::TargetId.eq(target.id))
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Pending))
        .count(db_conn)
        .await?;

    if existing_pending > 0 {
        return Err(CreateTicketRequestError::InvalidInput(
            "You already have a pending request for this target".into(),
        ));
    }

    let auto_approve =
        has_access && policy.ticket_auto_approve_existing_access && !target.ticket_require_approval;

    if auto_approve {
        let txn = begin_write(db_conn).await?;

        let (ticket_id, secret) = insert_self_service_ticket(
            &txn,
            minted_ticket(
                params.user_id,
                target.id,
                &window,
                effective_uses,
                &params.description,
                TicketOrigin::RoleAccess,
            )
            .map_err(CreateTicketRequestError::InvalidInput)?,
        )
        .await?;

        let request_id = Uuid::new_v4();
        let request = request_model(
            request_id,
            params.user_id,
            target.id,
            &window,
            params.description,
            TicketRequestStatus::Approved,
            None,
            Some(ticket_id),
            Some(OffsetDateTime::now_utc()),
        );
        let request_model = request.insert(&txn).await?;

        txn.commit().await?;

        audit_self_service_ticket(
            ticket_id,
            params.user_id,
            params.username.clone(),
            params.target_name.clone(),
        );
        info!(
            "Auto-approved ticket request {} for user {} to target {}",
            request_id, params.username, params.target_name
        );

        Ok(TicketRequestResult {
            request: request_model,
            target,
            auto_approved_secret: Some(secret),
        })
    } else {
        let request_id = Uuid::new_v4();
        let request = request_model(
            request_id,
            params.user_id,
            target.id,
            &window,
            params.description,
            TicketRequestStatus::Pending,
            None,
            None,
            None,
        );
        let request_model = request.insert(db_conn).await?;

        info!(
            "Created pending ticket request {} for user {} to target {}",
            request_id, params.username, params.target_name
        );

        Ok(TicketRequestResult {
            request: request_model,
            target,
            auto_approved_secret: None,
        })
    }
}

/// A self-service ticket is a working credential, so it is audited like an admin-issued one;
/// the user it was issued to is the actor. Emitted only after the minting transaction commits.
fn audit_self_service_ticket(ticket_id: Uuid, user_id: UserId, username: String, target: String) {
    AuditEvent::TicketCreated {
        ticket_id,
        user_id,
        username,
        target,
        actor_user_id: user_id,
    }
    .emit();
}

struct MintedTicket<'a> {
    user_id: UserId,
    target_id: TargetId,
    expiry: Option<OffsetDateTime>,
    valid_from: Option<OffsetDateTime>,
    schedule: Option<WeeklySchedule>,
    uses: Option<i16>,
    description: &'a str,
    origin: TicketOrigin,
}

#[allow(clippy::too_many_arguments)]
fn request_model(
    id: Uuid,
    user_id: UserId,
    target_id: TargetId,
    window: &ResolvedWindow,
    description: String,
    status: TicketRequestStatus,
    resolved_by: Option<UserId>,
    ticket_id: Option<Uuid>,
    resolved_at: Option<OffsetDateTime>,
) -> TicketRequest::ActiveModel {
    TicketRequest::ActiveModel {
        id: Set(id),
        user_id: Set(user_id),
        target_id: Set(target_id),
        requested_duration_seconds: Set(window.duration_seconds),
        valid_from: Set(window.valid_from),
        valid_until: Set(window.valid_until),
        timezone: Set(window.timezone.clone()),
        schedule: Set(window.schedule.clone()),
        description: Set(description),
        status: Set(status),
        resolved_by_user_id: Set(resolved_by),
        ticket_id: Set(ticket_id),
        created: Set(OffsetDateTime::now_utc()),
        resolved_at: Set(resolved_at),
        deny_reason: Set(None),
    }
}

/// Absolute windows are copied onto the ticket. A duration-only request starts
/// its clock at this call. Overflow is an error, not a panic.
fn minted_ticket<'a>(
    user_id: UserId,
    target_id: TargetId,
    window: &ResolvedWindow,
    uses: Option<i16>,
    description: &'a str,
    origin: TicketOrigin,
) -> Result<MintedTicket<'a>, String> {
    let now = OffsetDateTime::now_utc();
    let (valid_from, expiry, schedule) = if window.is_activation_relative() {
        let expiry = window
            .duration_seconds
            .map(|duration| {
                now.checked_add(Duration::seconds(duration))
                    .ok_or_else(|| "ticket expiry is out of range".to_string())
            })
            .transpose()?;
        (None, expiry, None)
    } else {
        (
            window.valid_from,
            window.valid_until,
            window.schedule.clone(),
        )
    };
    Ok(MintedTicket {
        user_id,
        target_id,
        expiry,
        valid_from,
        schedule,
        uses,
        description,
        origin,
    })
}

async fn insert_self_service_ticket(
    db_conn: &impl ConnectionTrait,
    ticket: MintedTicket<'_>,
) -> Result<(Uuid, Secret<String>), WarpgateError> {
    let secret = generate_ticket_secret();
    let ticket_id = Uuid::new_v4();

    let row = Ticket::ActiveModel {
        id: Set(ticket_id),
        secret_hash: Set(hash_secret(secret.expose_secret())),
        user_id: Set(ticket.user_id),
        target_id: Set(ticket.target_id),
        created: Set(OffsetDateTime::now_utc()),
        expiry: Set(ticket.expiry),
        valid_from: Set(ticket.valid_from),
        schedule: Set(ticket.schedule),
        uses_left: Set(ticket.uses),
        description: Set(ticket.description.to_string()),
        origin: Set(ticket.origin),
    };
    row.insert(db_conn).await?;

    Ok((ticket_id, secret))
}

#[derive(Debug)]
enum ClosedWindowResolution {
    /// The window is still open, or the request has no absolute end.
    Open,
    /// The row is no longer pending, and it is not expired. Do not approve it.
    NotPending,
}

/// If `request`'s absolute window has ended, mark that pending row expired and
/// record the approving admin (`resolved_by_user_id`, `resolved_at`), the same
/// columns a normal approve or deny fills in. The sweep has no actor and leaves
/// those columns untouched; this does not change that.
///
/// The update matches `status = Pending` only, like revoke, so a concurrent
/// approve, deny, or sweep is not overwritten. A lost race writes nothing.
async fn expire_pending_request_past_its_window(
    db: &impl ConnectionTrait,
    request: &TicketRequest::Model,
    admin_user_id: Option<UserId>,
    now: OffsetDateTime,
) -> Result<ClosedWindowResolution, WarpgateError> {
    let Some(until) = request.valid_until else {
        return Ok(ClosedWindowResolution::Open);
    };
    if until >= now {
        return Ok(ClosedWindowResolution::Open);
    }

    let updated = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Expired),
        )
        .col_expr(
            TicketRequest::Column::ResolvedByUserId,
            Expr::value(admin_user_id),
        )
        .col_expr(TicketRequest::Column::ResolvedAt, Expr::value(now))
        .filter(TicketRequest::Column::Id.eq(request.id))
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Pending))
        .exec(db)
        .await?;
    if updated.rows_affected == 0 {
        let current = TicketRequest::Entity::find_by_id(request.id)
            .one(db)
            .await?;
        // Still pending means the conditional update did not land; do not fall
        // through and approve a window that has already ended. Already expired
        // means a sweep or another approve closed it. Leave that row alone.
        let ended = current.is_some_and(|row| {
            matches!(
                row.status,
                TicketRequestStatus::Pending | TicketRequestStatus::Expired
            )
        });
        if !ended {
            return Ok(ClosedWindowResolution::NotPending);
        }
    }

    Err(WarpgateError::InvalidRequest(
        "the access window has already ended".into(),
    ))
}

// A race test parks every caller here after it has observed `Pending` and
// before it writes, so the conditional updates run together. Nothing waits
// unless that test has opened the gate.
#[cfg(test)]
tokio::task_local! {
    static PENDING_TRANSITION_GATE: Arc<tokio::sync::Barrier>;
}

#[cfg(test)]
async fn wait_to_transition_pending() {
    if let Ok(gate) = PENDING_TRANSITION_GATE.try_with(Arc::clone) {
        gate.wait().await;
    }
}

pub async fn approve_ticket_request(
    db: &sea_orm::DatabaseConnection,
    request_id: Uuid,
    admin_user_id: Option<UserId>,
) -> Result<Option<TicketRequest::Model>, WarpgateError> {
    let db_conn = db;

    let Some(request) = TicketRequest::Entity::find_by_id(request_id)
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Pending))
        .one(db_conn)
        .await?
    else {
        return Ok(None);
    };

    let user_exists = warpgate_db_entities::User::Entity::find_by_id(request.user_id)
        .count(db_conn)
        .await?
        > 0;

    if !user_exists {
        return Err(WarpgateError::UserNotFound(request.user_id.to_string()));
    }

    let target_exists = Target::Entity::find_by_id(request.target_id)
        .count(db_conn)
        .await?
        > 0;

    if !target_exists {
        return Err(WarpgateError::from(anyhow!("Target no longer exists")));
    }

    // The approver is about to bind the stored window. A window that has
    // already closed is expired here, not only by the sweep, so it cannot be
    // approved into a credential that activation would then have to reject.
    let now = OffsetDateTime::now_utc();
    if matches!(
        expire_pending_request_past_its_window(db_conn, &request, admin_user_id, now).await?,
        ClosedWindowResolution::NotPending
    ) {
        return Ok(None);
    }

    // The checks above are a snapshot. The write itself matches `status =
    // Pending`, like the closed-window expiry and like revoke, so a concurrent
    // approve, deny, or sweep is not overwritten. A lost race writes nothing.
    #[cfg(test)]
    wait_to_transition_pending().await;

    let resolved_at = OffsetDateTime::now_utc();
    let updated = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Approved),
        )
        .col_expr(
            TicketRequest::Column::ResolvedByUserId,
            Expr::value(admin_user_id),
        )
        .col_expr(TicketRequest::Column::ResolvedAt, Expr::value(resolved_at))
        .filter(TicketRequest::Column::Id.eq(request_id))
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Pending))
        .exec(db_conn)
        .await?;
    if updated.rows_affected == 0 {
        return Ok(None);
    }
    let Some(row) = TicketRequest::Entity::find_by_id(request_id)
        .one(db_conn)
        .await?
    else {
        return Ok(None);
    };

    info!(
        "Admin {:?} approved ticket request {}",
        admin_user_id, request_id
    );

    Ok(Some(row))
}

#[derive(Debug, thiserror::Error)]
pub enum ActivateTicketRequestError {
    #[error("ticket request not found")]
    NotFound,
    #[error("ticket request already activated")]
    AlreadyActivated,
    #[error("the requested target no longer exists")]
    TargetGone,
    #[error("{0}")]
    Rejected(String),
    #[error(transparent)]
    Internal(#[from] WarpgateError),
}

impl From<sea_orm::DbErr> for ActivateTicketRequestError {
    fn from(e: sea_orm::DbErr) -> Self {
        Self::Internal(e.into())
    }
}

pub async fn activate_ticket_request(
    db: &sea_orm::DatabaseConnection,
    request_id: Uuid,
    user_id: UserId,
) -> Result<ActivatedTicket, ActivateTicketRequestError> {
    let db_conn = db;

    let Some(request) = TicketRequest::Entity::find_by_id(request_id)
        .filter(TicketRequest::Column::UserId.eq(user_id))
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Approved))
        .one(db_conn)
        .await?
    else {
        return Err(ActivateTicketRequestError::NotFound);
    };

    // Ticket is only created on activation, not on approval — this prevents
    // the duration clock from starting before the user is ready to connect
    if request.ticket_id.is_some() {
        return Err(ActivateTicketRequestError::AlreadyActivated);
    }

    let target = Target::Entity::find_by_id(request.target_id)
        .one(db_conn)
        .await?;

    let Some(target) = target else {
        return Err(ActivateTicketRequestError::TargetGone);
    };

    let policy = Parameters::Entity::get(db_conn).await?;
    let max_duration = target
        .ticket_max_duration_seconds
        .or(policy.ticket_max_duration_seconds);
    let limits = WindowLimits {
        max_duration_seconds: max_duration,
        max_schedule_span_seconds: policy.ticket_max_schedule_span_seconds,
    };
    let now = OffsetDateTime::now_utc();
    let mut window = window_of(&request);
    if window.is_activation_relative() {
        // Re-cap a duration-only ticket in case the maximum was lowered after approval.
        window.duration_seconds = match (window.duration_seconds, max_duration) {
            (Some(duration), Some(max)) => Some(duration.min(max)),
            (Some(duration), None) => Some(duration),
            (None, max) => max,
        };
        if let Some(resolved_at) = request.resolved_at {
            // Overflow means the deadline is past the representable range, so
            // the approval has not expired. A panicking add would kill the caller.
            match approval_deadline(resolved_at, policy.ticket_approval_grace_seconds) {
                Some(deadline) if deadline < now => {
                    return Err(ActivateTicketRequestError::Rejected(
                        "the approval expired before it was activated".into(),
                    ));
                }
                Some(_) => {}
                None => {
                    warn!(
                        grace = policy.ticket_approval_grace_seconds,
                        "approval grace is out of range; treating the approval as not yet expired"
                    );
                }
            }
        }
    } else if let Err(message) = recheck_resolved_window(&window, limits, now) {
        return Err(ActivateTicketRequestError::Rejected(message));
    }

    let max_uses = target.ticket_max_uses.or(policy.ticket_max_uses);

    // Looked up before minting, so a failure here cannot leave a ticket the user never receives.
    let username = warpgate_db_entities::User::Entity::find_by_id(user_id)
        .one(db_conn)
        .await?
        .map_or_default(|user| user.username);

    let txn = begin_write(db_conn).await?;

    let (ticket_id, secret) = insert_self_service_ticket(
        &txn,
        minted_ticket(
            request.user_id,
            request.target_id,
            &window,
            max_uses,
            &request.description,
            TicketOrigin::AdminApproved,
        )
        .map_err(ActivateTicketRequestError::Rejected)?,
    )
    .await?;

    let update_res = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::TicketId,
            Expr::value(Some(ticket_id)),
        )
        .filter(TicketRequest::Column::Id.eq(request_id))
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Approved))
        .filter(TicketRequest::Column::TicketId.is_null())
        .exec(&txn)
        .await?;
    if update_res.rows_affected == 0 {
        return Err(ActivateTicketRequestError::AlreadyActivated);
    }

    let mut updated = request;
    updated.ticket_id = Some(ticket_id);

    txn.commit().await?;

    audit_self_service_ticket(ticket_id, user_id, username, target.name.clone());
    info!(
        "User activated approved ticket request {}, ticket {} created",
        request_id, ticket_id
    );

    Ok(ActivatedTicket {
        request: updated,
        target,
        secret,
    })
}

pub async fn deny_ticket_request(
    db: &sea_orm::DatabaseConnection,
    request_id: Uuid,
    admin_user_id: Option<UserId>,
    reason: Option<String>,
) -> Result<Option<TicketRequest::Model>, WarpgateError> {
    let db_conn = db;

    // Observed before the write. The update below repeats the Pending check
    // in the database, so this snapshot is not what authorizes the change.
    if TicketRequest::Entity::find_by_id(request_id)
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Pending))
        .one(db_conn)
        .await?
        .is_none()
    {
        return Ok(None);
    }

    let reason = reason.map(|r| {
        if r.chars().count() > 2000 {
            r.chars().take(2000).collect::<String>()
        } else {
            r
        }
    });

    // Same compare-and-set as approve. A deny that loses the race must not
    // stamp a deny reason onto a row another caller already resolved.
    #[cfg(test)]
    wait_to_transition_pending().await;

    let resolved_at = OffsetDateTime::now_utc();
    let updated = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Denied),
        )
        .col_expr(
            TicketRequest::Column::ResolvedByUserId,
            Expr::value(admin_user_id),
        )
        .col_expr(TicketRequest::Column::ResolvedAt, Expr::value(resolved_at))
        .col_expr(TicketRequest::Column::DenyReason, Expr::value(reason))
        .filter(TicketRequest::Column::Id.eq(request_id))
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Pending))
        .exec(db_conn)
        .await?;
    if updated.rows_affected == 0 {
        return Ok(None);
    }
    let Some(row) = TicketRequest::Entity::find_by_id(request_id)
        .one(db_conn)
        .await?
    else {
        return Ok(None);
    };

    info!(
        "Admin {:?} denied ticket request {}",
        admin_user_id, request_id
    );

    Ok(Some(row))
}

fn window_of(request: &TicketRequest::Model) -> ResolvedWindow {
    ResolvedWindow {
        valid_from: request.valid_from,
        valid_until: request.valid_until,
        duration_seconds: request.requested_duration_seconds,
        timezone: request.timezone.clone(),
        schedule: request.schedule.clone(),
    }
}

/// Withdraw an approval that has not been activated. Activated tickets are
/// removed with the ticket itself, which also closes sessions it admitted.
pub async fn revoke_ticket_request(
    db: &sea_orm::DatabaseConnection,
    request_id: Uuid,
    admin_user_id: Option<UserId>,
    reason: Option<String>,
) -> Result<Option<TicketRequest::Model>, WarpgateError> {
    let reason = reason.map(|reason| {
        if reason.chars().count() > 2000 {
            reason.chars().take(2000).collect()
        } else {
            reason
        }
    });

    // Conditional, so a concurrent activation that already wrote ticket_id wins
    // and this revoke cannot mark a live ticket as revoked.
    let updated = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Revoked),
        )
        .col_expr(TicketRequest::Column::DenyReason, Expr::value(reason))
        .filter(TicketRequest::Column::Id.eq(request_id))
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Approved))
        .filter(TicketRequest::Column::TicketId.is_null())
        .exec(db)
        .await?;
    if updated.rows_affected == 0 {
        return Ok(None);
    }
    let Some(row) = TicketRequest::Entity::find_by_id(request_id)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    info!(
        "Admin {:?} revoked ticket request {}",
        admin_user_id, request_id
    );
    Ok(Some(row))
}

/// `None` when adding the grace would overflow. Callers treat that as "not yet expired".
fn approval_deadline(resolved_at: OffsetDateTime, grace_seconds: i64) -> Option<OffsetDateTime> {
    if grace_seconds < 0 {
        return None;
    }
    resolved_at.checked_add(Duration::seconds(grace_seconds))
}

/// `None` when subtracting the grace would overflow. The sweep then skips grace expiry.
fn grace_cutoff(now: OffsetDateTime, grace_seconds: i64) -> Option<OffsetDateTime> {
    if grace_seconds < 0 {
        return None;
    }
    now.checked_sub(Duration::seconds(grace_seconds))
}

/// Marks approvals whose window has closed, and duration-only approvals that
/// were not activated within the grace period. Pending requests with an
/// absolute end are expired too, so they cannot be approved afterwards.
///
/// The window comparison is the true instant. An approved request for a window
/// that has not opened yet stays approved; activation is what mints the
/// credential, and the credential is usable only once `valid_from` has arrived.
/// Grace applies only to duration-only approvals (`valid_from`, `valid_until`,
/// and `schedule` all null), counted from `resolved_at`, not from the window.
pub async fn expire_lapsed_ticket_requests(
    db: &sea_orm::DatabaseConnection,
) -> Result<u64, WarpgateError> {
    let policy = Parameters::Entity::get(db).await?;
    let now = OffsetDateTime::now_utc();

    let by_window = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Expired),
        )
        .filter(
            TicketRequest::Column::Status
                .is_in([TicketRequestStatus::Pending, TicketRequestStatus::Approved]),
        )
        .filter(TicketRequest::Column::TicketId.is_null())
        .filter(crate::db::instant_before(
            db.get_database_backend(),
            Expr::col(TicketRequest::Column::ValidUntil),
            now,
        ))
        .exec(db)
        .await?;

    let Some(grace_cutoff) = grace_cutoff(now, policy.ticket_approval_grace_seconds) else {
        error!(
            grace = policy.ticket_approval_grace_seconds,
            "ticket approval grace is out of range; skipping grace expiry"
        );
        return Ok(by_window.rows_affected);
    };

    let by_grace = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Expired),
        )
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Approved))
        .filter(TicketRequest::Column::TicketId.is_null())
        .filter(TicketRequest::Column::ValidUntil.is_null())
        .filter(TicketRequest::Column::ValidFrom.is_null())
        .filter(TicketRequest::Column::Schedule.is_null())
        .filter(TicketRequest::Column::ResolvedAt.lt(grace_cutoff))
        .exec(db)
        .await?;

    let expired = by_window.rows_affected + by_grace.rows_affected;
    if expired > 0 {
        info!("Expired {expired} unactivated ticket requests");
    }
    Ok(expired)
}

pub async fn list_ticket_requests(
    db: &sea_orm::DatabaseConnection,
    status_filter: Option<TicketRequestStatus>,
) -> Result<Vec<TicketRequest::Model>, WarpgateError> {
    load_ticket_requests(db, status_filter, None).await
}

/// The signed-in user's requests. One unreadable timestamp must not fail the list.
pub async fn list_user_ticket_requests(
    db: &sea_orm::DatabaseConnection,
    user_id: UserId,
) -> Result<Vec<TicketRequest::Model>, WarpgateError> {
    load_ticket_requests(db, None, Some(user_id)).await
}

/// One request, with an unreadable optional timestamp omitted from the value.
pub async fn load_ticket_request(
    db: &sea_orm::DatabaseConnection,
    id: Uuid,
) -> Result<Option<TicketRequest::Model>, WarpgateError> {
    Ok(load_ticket_requests(db, None, None)
        .await?
        .into_iter()
        .find(|request| request.id == id))
}

async fn load_ticket_requests(
    db: &sea_orm::DatabaseConnection,
    status_filter: Option<TicketRequestStatus>,
    user_id: Option<UserId>,
) -> Result<Vec<TicketRequest::Model>, WarpgateError> {
    if db.get_database_backend() != sea_orm::DatabaseBackend::Sqlite {
        let mut query = TicketRequest::Entity::find().order_by_desc(TicketRequest::Column::Created);
        if let Some(status) = status_filter {
            query = query.filter(TicketRequest::Column::Status.eq(status));
        }
        if let Some(user_id) = user_id {
            query = query.filter(TicketRequest::Column::UserId.eq(user_id));
        }
        return Ok(query.all(db).await?);
    }

    // SQLite stores the times as text. One value sqlx cannot parse makes
    // `Entity::find().all()` fail the whole list. Read the text ourselves,
    // omit the bad field, and leave the stored value alone so expiry still
    // treats it as already past.
    let mut sql = String::from(
        "SELECT id, user_id, target_id, requested_duration_seconds, valid_from, valid_until, \
         timezone, schedule, description, status, resolved_by_user_id, ticket_id, created, \
         resolved_at, deny_reason FROM ticket_requests WHERE 1=1",
    );
    if let Some(status) = status_filter {
        sql.push_str(" AND status = '");
        sql.push_str(status_text(status));
        sql.push('\'');
    }
    let rows = if let Some(user_id) = user_id {
        sql.push_str(" AND user_id = ? ORDER BY created DESC");
        db.query_all_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            sql,
            [user_id.0.into()],
        ))
        .await?
    } else {
        sql.push_str(" ORDER BY created DESC");
        db.query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            sql,
        ))
        .await?
    };

    let mut requests = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(request) = ticket_request_from_sqlite_row(&row) {
            requests.push(request);
        }
    }
    Ok(requests)
}

fn status_text(status: TicketRequestStatus) -> &'static str {
    match status {
        TicketRequestStatus::Pending => "pending",
        TicketRequestStatus::Approved => "approved",
        TicketRequestStatus::Denied => "denied",
        TicketRequestStatus::Revoked => "revoked",
        TicketRequestStatus::Expired => "expired",
    }
}

fn ticket_request_from_sqlite_row(row: &sea_orm::QueryResult) -> Option<TicketRequest::Model> {
    let id: Uuid = row.try_get("", "id").ok()?;
    let created = match sqlite_instant(row, "created", id) {
        Some(created) => created,
        None => {
            error!(
                request_id = %id,
                "ticket request created time is missing or unreadable; leaving it out of the list"
            );
            return None;
        }
    };
    let status = row
        .try_get::<String>("", "status")
        .ok()
        .and_then(|text| status_from_text(&text))?;
    Some(TicketRequest::Model {
        id,
        user_id: UserId(row.try_get("", "user_id").ok()?),
        target_id: TargetId(row.try_get("", "target_id").ok()?),
        requested_duration_seconds: row.try_get("", "requested_duration_seconds").ok()?,
        valid_from: sqlite_instant(row, "valid_from", id),
        valid_until: sqlite_instant(row, "valid_until", id),
        timezone: row.try_get("", "timezone").ok()?,
        schedule: sqlite_schedule(row, id),
        description: row.try_get("", "description").ok()?,
        status,
        resolved_by_user_id: row
            .try_get::<Option<Uuid>>("", "resolved_by_user_id")
            .ok()?
            .map(UserId),
        ticket_id: row.try_get("", "ticket_id").ok()?,
        created,
        resolved_at: sqlite_instant(row, "resolved_at", id),
        deny_reason: row.try_get("", "deny_reason").ok()?,
    })
}

fn status_from_text(text: &str) -> Option<TicketRequestStatus> {
    Some(match text {
        "pending" => TicketRequestStatus::Pending,
        "approved" => TicketRequestStatus::Approved,
        "denied" => TicketRequestStatus::Denied,
        "revoked" => TicketRequestStatus::Revoked,
        "expired" => TicketRequestStatus::Expired,
        _ => return None,
    })
}

/// `None` for SQL NULL and for text that is not a timestamp. The second case is logged.
fn sqlite_instant(row: &sea_orm::QueryResult, column: &str, id: Uuid) -> Option<OffsetDateTime> {
    let text: Option<String> = match row.try_get("", column) {
        Ok(text) => text,
        Err(_) => match row.try_get::<Option<i64>>("", column) {
            Ok(Some(epoch)) => {
                return OffsetDateTime::from_unix_timestamp(epoch).ok();
            }
            _ => {
                warn!(
                    request_id = %id,
                    column,
                    "ticket request timestamp could not be read; omitting it from the response"
                );
                return None;
            }
        },
    };
    let Some(text) = text else {
        return None;
    };
    if let Ok(instant) =
        OffsetDateTime::parse(&text, &time::format_description::well_known::Rfc3339)
    {
        return Some(instant);
    }
    if let Ok(epoch) = text.parse::<i64>()
        && let Ok(instant) = OffsetDateTime::from_unix_timestamp(epoch)
    {
        return Some(instant);
    }
    warn!(
        request_id = %id,
        column,
        value = %text,
        "ticket request timestamp is unreadable; omitting it from the response"
    );
    None
}

fn sqlite_schedule(row: &sea_orm::QueryResult, id: Uuid) -> Option<WeeklySchedule> {
    let text: Option<String> = row.try_get("", "schedule").ok()?;
    let text = text?;
    match serde_json::from_str(&text) {
        Ok(schedule) => Some(schedule),
        Err(error) => {
            warn!(
                request_id = %id,
                %error,
                "ticket request schedule is unreadable; omitting it from the response"
            );
            None
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use std::sync::Arc;

    use sea_orm::ActiveValue::Set;
    use sea_orm::{
        ActiveModelTrait, ConnectionTrait, Database, DatabaseBackend, EntityTrait, QueryFilter,
        QueryTrait, Statement,
    };
    use time::format_description::well_known::Rfc3339;
    use time::{Duration, OffsetDateTime, UtcOffset};
    use warpgate_common::{
        AccessDenial, ScheduleDay, TargetHTTPOptions, TargetOptions, Tls, UserId, WeeklySchedule,
    };
    use warpgate_db_entities::Parameters::{ConfigMigrationValues, set_config_migration_values};
    use warpgate_db_entities::{Parameters, Target, Ticket, TicketRequest, User};

    use super::*;
    use crate::{ConfigProviderEnum, DatabaseConfigProvider};

    async fn fixture() -> (
        sea_orm::DatabaseConnection,
        Arc<ConfigProviderEnum>,
        UserId,
        String,
    ) {
        set_config_migration_values(ConfigMigrationValues::default());
        let db = Database::connect("sqlite::memory:").await.unwrap();
        warpgate_db_migrations::migrate_database(&db).await.unwrap();
        let mut policy: Parameters::ActiveModel =
            Parameters::Entity::get(&db).await.unwrap().into();
        policy.ticket_self_service_enabled = Set(true);
        policy.ticket_auto_approve_existing_access = Set(false);
        policy.ticket_request_show_all_targets = Set(true);
        policy.ticket_approval_grace_seconds = Set(3600);
        policy.ticket_max_duration_seconds = Set(Some(8 * 3600));
        policy.ticket_max_schedule_span_seconds = Set(Some(14 * 24 * 3600));
        policy.update(&db).await.unwrap();

        let user_id = UserId(Uuid::new_v4());
        User::ActiveModel {
            id: Set(user_id),
            username: Set("alice".into()),
            description: Set(String::new()),
            credential_policy: Set(serde_json::json!({})),
            rate_limit_bytes_per_second: Set(None),
            ldap_server_id: Set(None),
            ldap_object_uuid: Set(None),
            allowed_ip_ranges: Set(serde_json::Value::Null),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let options = TargetOptions::Http(TargetHTTPOptions {
            url: "http://target".into(),
            tls: Tls::default(),
            headers: Default::default(),
            external_host: None,
        });
        Target::ActiveModel {
            id: Set(warpgate_common::TargetId(Uuid::new_v4())),
            name: Set("web".into()),
            description: Set(String::new()),
            kind: Set(Target::TargetKind::Http),
            options: Set(serde_json::to_value(&options).unwrap()),
            rate_limit_bytes_per_second: Set(None),
            group_id: Set(None),
            ticket_max_duration_seconds: Set(None),
            ticket_requests_disabled: Set(false),
            ticket_require_approval: Set(false),
            ticket_max_uses: Set(None),
            require_approval: Set(false),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        let config = Arc::new(DatabaseConfigProvider::without_policy(&db).into());
        (db, config, user_id, "web".into())
    }

    fn params(user_id: UserId, window: ResolvedWindow) -> CreateTicketRequestParams {
        CreateTicketRequestParams {
            user_id,
            username: "alice".into(),
            target_name: "web".into(),
            duration_seconds: window.duration_seconds,
            valid_from: window.valid_from,
            valid_until: window.valid_until,
            timezone: window.timezone,
            schedule: window.schedule,
            description: "maintenance".into(),
        }
    }

    #[tokio::test]
    async fn absolute_window_is_what_the_approver_stores_and_what_activation_mints() {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() + Duration::hours(2);
        let end = start + Duration::hours(1);
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(start),
                valid_until: Some(end),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "maintenance".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(created.request.status, TicketRequestStatus::Pending);
        assert_eq!(created.request.valid_from, Some(start));
        assert_eq!(created.request.valid_until, Some(end));
        assert_eq!(created.request.timezone.as_deref(), Some("UTC"));

        let approved = approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approved.valid_from, Some(start));
        assert_eq!(approved.valid_until, Some(end));

        let activated = activate_ticket_request(&db, approved.id, user_id)
            .await
            .unwrap();
        let ticket = Ticket::Entity::find_by_id(activated.request.ticket_id.unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ticket.valid_from, Some(start));
        assert_eq!(ticket.expiry, Some(end));
        assert!(ticket.schedule.is_none());
    }

    #[tokio::test]
    async fn start_plus_duration_is_stored_as_an_absolute_end() {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() + Duration::hours(3);
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: Some(3600),
                valid_from: Some(start),
                valid_until: None,
                timezone: Some("Europe/Berlin".into()),
                schedule: None,
                description: "window".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            created.request.valid_until,
            Some(start + Duration::seconds(3600))
        );
    }

    #[tokio::test]
    async fn a_window_longer_than_the_maximum_is_rejected() {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() + Duration::hours(1);
        let rejected = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(start),
                valid_until: Some(start + Duration::hours(9)),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "too long".into(),
            },
        )
        .await;
        assert!(
            rejected.is_err(),
            "a window past the maximum must be rejected"
        );
        if let Err(error) = rejected {
            assert!(error.to_string().contains("exceeds maximum"));
        }
    }

    #[tokio::test]
    async fn unactivated_approval_expires_when_its_window_ends_and_cannot_be_activated() {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() - Duration::hours(2);
        let end = OffsetDateTime::now_utc() + Duration::seconds(2);
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(start),
                valid_until: Some(end),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "short".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();

        let mut row: TicketRequest::ActiveModel =
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .into();
        row.valid_until = Set(Some(OffsetDateTime::now_utc() - Duration::seconds(1)));
        row.update(&db).await.unwrap();

        assert!(expire_lapsed_ticket_requests(&db).await.unwrap() >= 1);
        let expired = TicketRequest::Entity::find_by_id(created.request.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(expired.status, TicketRequestStatus::Expired);
        assert!(
            activate_ticket_request(&db, created.request.id, user_id)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn duration_only_approval_expires_after_the_grace_period() {
        let (db, config, user_id, _) = fixture().await;
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: Some(600),
                valid_from: None,
                valid_until: None,
                timezone: None,
                schedule: None,
                description: "later".into(),
            },
        )
        .await
        .unwrap();
        assert!(created.request.valid_until.is_none());
        approve_ticket_request(&db, created.request.id, None)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 0);
        let mut row: TicketRequest::ActiveModel =
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .into();
        row.resolved_at = Set(Some(OffsetDateTime::now_utc() - Duration::seconds(3601)));
        row.update(&db).await.unwrap();
        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 1);
        assert_eq!(
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .status,
            TicketRequestStatus::Expired
        );
    }

    #[tokio::test]
    async fn an_admin_can_revoke_an_approved_request_before_activation() {
        let (db, config, user_id, _) = fixture().await;
        let created = create_ticket_request(
            &db,
            &config,
            params(
                user_id,
                ResolvedWindow {
                    valid_from: None,
                    valid_until: None,
                    duration_seconds: Some(600),
                    timezone: None,
                    schedule: None,
                },
            ),
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        let revoked = revoke_ticket_request(
            &db,
            created.request.id,
            Some(user_id),
            Some("plans changed".into()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(revoked.status, TicketRequestStatus::Revoked);
        assert_eq!(revoked.deny_reason.as_deref(), Some("plans changed"));
        assert!(
            revoke_ticket_request(&db, created.request.id, Some(user_id), None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            activate_ticket_request(&db, created.request.id, user_id).await,
            Err(ActivateTicketRequestError::NotFound)
        ));
    }

    #[tokio::test]
    async fn approving_after_the_window_is_rejected() {
        let (db, config, user_id, _) = fixture().await;
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(OffsetDateTime::now_utc() - Duration::minutes(30)),
                valid_until: Some(OffsetDateTime::now_utc() + Duration::minutes(30)),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "soon".into(),
            },
        )
        .await
        .unwrap();
        let request_id = created.request.id;
        let mut row: TicketRequest::ActiveModel = created.request.into();
        row.valid_until = Set(Some(OffsetDateTime::now_utc() - Duration::seconds(5)));
        row.update(&db).await.unwrap();
        let admin_id = UserId(Uuid::new_v4());
        let error = approve_ticket_request(&db, request_id, Some(admin_id))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("already ended"));
        let stored = TicketRequest::Entity::find_by_id(request_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, TicketRequestStatus::Expired);
        assert_eq!(stored.resolved_by_user_id, Some(admin_id));
        let resolved_at = stored.resolved_at.unwrap();
        let now = OffsetDateTime::now_utc();
        assert!(resolved_at <= now + Duration::seconds(2));
        assert!(resolved_at >= now - Duration::seconds(30));
        assert!(stored.deny_reason.is_none());
        assert!(
            approve_ticket_request(&db, request_id, Some(admin_id))
                .await
                .unwrap()
                .is_none()
        );
    }

    async fn closed_pending_request() -> (sea_orm::DatabaseConnection, UserId, TicketRequest::Model)
    {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() - Duration::minutes(30);
        let created = create_ticket_request(
            &db,
            &config,
            params(
                user_id,
                ResolvedWindow {
                    valid_from: Some(start),
                    valid_until: Some(start + Duration::hours(1)),
                    duration_seconds: None,
                    timezone: Some("UTC".into()),
                    schedule: None,
                },
            ),
        )
        .await
        .unwrap();
        let mut row: TicketRequest::ActiveModel = created.request.into();
        row.valid_until = Set(Some(OffsetDateTime::now_utc() - Duration::seconds(5)));
        let pending = row.update(&db).await.unwrap();
        (db, user_id, pending)
    }

    async fn assert_unchanged(db: &sea_orm::DatabaseConnection, before: TicketRequest::Model) {
        let after = TicketRequest::Entity::find_by_id(before.id)
            .one(db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn auto_expire_records_the_time_when_the_approver_has_no_user_id() {
        // The admin token has no user id. The row is still resolved, with no resolver.
        let (db, _user_id, pending) = closed_pending_request().await;
        let error = approve_ticket_request(&db, pending.id, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("already ended"));
        let stored = TicketRequest::Entity::find_by_id(pending.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, TicketRequestStatus::Expired);
        assert!(stored.resolved_by_user_id.is_none());
        assert!(stored.resolved_at.is_some());
    }

    #[tokio::test]
    async fn auto_expire_does_not_overwrite_a_row_that_left_pending() {
        // The snapshot is what approve already loaded. The row then leaves
        // Pending, as a concurrent approve or deny would, before the write.
        for status in [TicketRequestStatus::Denied, TicketRequestStatus::Approved] {
            let (db, user_id, pending) = closed_pending_request().await;
            let other = UserId(Uuid::new_v4());
            let mut resolved: TicketRequest::ActiveModel = pending.clone().into();
            resolved.status = Set(status);
            resolved.resolved_by_user_id = Set(Some(other));
            resolved.resolved_at = Set(Some(OffsetDateTime::now_utc() - Duration::minutes(2)));
            resolved.deny_reason = Set(Some("kept".into()));
            resolved.update(&db).await.unwrap();
            let before = TicketRequest::Entity::find_by_id(pending.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap();

            let outcome = expire_pending_request_past_its_window(
                &db,
                &pending,
                Some(user_id),
                OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
            assert!(matches!(outcome, ClosedWindowResolution::NotPending));
            assert_unchanged(&db, before).await;
        }
    }

    #[tokio::test]
    async fn auto_expire_does_not_restamp_a_row_the_sweep_already_expired() {
        let (db, user_id, pending) = closed_pending_request().await;
        let mut expired: TicketRequest::ActiveModel = pending.clone().into();
        expired.status = Set(TicketRequestStatus::Expired);
        expired.update(&db).await.unwrap();
        let before = TicketRequest::Entity::find_by_id(pending.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert!(before.resolved_by_user_id.is_none());
        assert!(before.resolved_at.is_none());

        let error = expire_pending_request_past_its_window(
            &db,
            &pending,
            Some(user_id),
            OffsetDateTime::now_utc(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("already ended"));
        assert_unchanged(&db, before).await;
    }

    #[tokio::test]
    async fn a_pending_request_expires_when_its_window_ends() {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() - Duration::minutes(30);
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(start),
                valid_until: Some(start + Duration::hours(1)),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "still pending".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(created.request.status, TicketRequestStatus::Pending);
        let request_id = created.request.id;
        let mut row: TicketRequest::ActiveModel = created.request.into();
        row.valid_until = Set(Some(OffsetDateTime::now_utc() - Duration::seconds(5)));
        row.update(&db).await.unwrap();

        assert!(expire_lapsed_ticket_requests(&db).await.unwrap() >= 1);
        assert_eq!(
            TicketRequest::Entity::find_by_id(request_id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .status,
            TicketRequestStatus::Expired
        );
        assert!(
            approve_ticket_request(&db, request_id, Some(user_id))
                .await
                .unwrap()
                .is_none()
        );
    }

    async fn set_caps(
        db: &sea_orm::DatabaseConnection,
        max_duration_seconds: Option<i64>,
        max_schedule_span_seconds: Option<i64>,
    ) {
        let mut policy: Parameters::ActiveModel = Parameters::Entity::get(db).await.unwrap().into();
        policy.ticket_max_duration_seconds = Set(max_duration_seconds);
        policy.ticket_max_schedule_span_seconds = Set(max_schedule_span_seconds);
        policy.update(db).await.unwrap();
    }

    #[tokio::test]
    async fn activation_refuses_a_window_that_exceeds_a_tightened_cap() {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() + Duration::hours(1);
        let end = start + Duration::hours(2);
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(start),
                valid_until: Some(end),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "two hours".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();

        // The window was legal under the 8h cap. A later 1h cap must not mint it.
        set_caps(&db, Some(3600), Some(14 * 24 * 3600)).await;
        let message = activate_ticket_request(&db, created.request.id, user_id)
            .await
            .err()
            .map(|error| error.to_string());
        assert!(
            message
                .as_deref()
                .is_some_and(|text| text.contains("exceeds maximum")),
            "activation should refuse a window past the tightened cap, got {message:?}"
        );
        assert!(
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .ticket_id
                .is_none()
        );
        assert!(Ticket::Entity::find().all(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn activation_refuses_a_schedule_that_exceeds_a_tightened_span_cap() {
        let (db, config, user_id, _) = fixture().await;
        let schedule = WeeklySchedule {
            days: vec![
                ScheduleDay::Mon,
                ScheduleDay::Tue,
                ScheduleDay::Wed,
                ScheduleDay::Thu,
                ScheduleDay::Fri,
                ScheduleDay::Sat,
                ScheduleDay::Sun,
            ],
            start: "09:00".into(),
            end: "11:00".into(),
            timezone: "UTC".into(),
        };
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: None,
                valid_until: Some(OffsetDateTime::now_utc() + Duration::days(5)),
                timezone: Some("UTC".into()),
                schedule: Some(schedule),
                description: "five days".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();

        set_caps(&db, Some(8 * 3600), Some(24 * 3600)).await;
        let message = activate_ticket_request(&db, created.request.id, user_id)
            .await
            .err()
            .map(|error| error.to_string());
        assert!(
            message
                .as_deref()
                .is_some_and(|text| text.contains("schedule exceeds")),
            "activation should refuse a schedule past the tightened span, got {message:?}"
        );
        assert!(Ticket::Entity::find().all(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn activation_still_mints_a_window_that_fits_the_tightened_cap() {
        let (db, config, user_id, _) = fixture().await;
        let start = OffsetDateTime::now_utc() + Duration::hours(1);
        let end = start + Duration::hours(2);
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(start),
                valid_until: Some(end),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "still fits".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        set_caps(&db, Some(3 * 3600), Some(14 * 24 * 3600)).await;
        let activated = activate_ticket_request(&db, created.request.id, user_id)
            .await
            .unwrap();
        let ticket = Ticket::Entity::find_by_id(activated.request.ticket_id.unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ticket.valid_from, Some(start));
        assert_eq!(ticket.expiry, Some(end));
    }

    #[tokio::test]
    async fn a_lowered_duration_cap_shortens_a_duration_only_ticket() {
        let (db, config, user_id, _) = fixture().await;
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: Some(2 * 3600),
                valid_from: None,
                valid_until: None,
                timezone: None,
                schedule: None,
                description: "two hours from activation".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        set_caps(&db, Some(3600), Some(14 * 24 * 3600)).await;
        let activated = activate_ticket_request(&db, created.request.id, user_id)
            .await
            .unwrap();
        let ticket = Ticket::Entity::find_by_id(activated.request.ticket_id.unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let remaining = (ticket.expiry.unwrap() - OffsetDateTime::now_utc()).whole_seconds();
        assert!(
            (1..3601).contains(&remaining),
            "minted {remaining}s, which is longer than the tightened cap"
        );
    }

    #[tokio::test]
    async fn weekly_schedule_is_copied_onto_the_activated_ticket() {
        let (db, config, user_id, _) = fixture().await;
        let schedule = WeeklySchedule {
            days: vec![
                ScheduleDay::Mon,
                ScheduleDay::Tue,
                ScheduleDay::Wed,
                ScheduleDay::Thu,
                ScheduleDay::Fri,
            ],
            start: "9:00".into(),
            end: "17:00".into(),
            timezone: "Europe/Berlin".into(),
        };
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: None,
                valid_until: Some(OffsetDateTime::now_utc() + Duration::days(5)),
                timezone: Some("Europe/Berlin".into()),
                schedule: Some(schedule),
                description: "business hours".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(created.request.schedule.as_ref().unwrap().start, "09:00");
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        let activated = activate_ticket_request(&db, created.request.id, user_id)
            .await
            .unwrap();
        let ticket = Ticket::Entity::find_by_id(activated.request.ticket_id.unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let stored = ticket.schedule.unwrap();
        assert_eq!(stored.timezone, "Europe/Berlin");
        assert_eq!(stored.start, "09:00");
        assert!(stored.days.contains(&ScheduleDay::Fri));
        assert!(!stored.days.contains(&ScheduleDay::Sat));
    }

    async fn set_grace(db: &sea_orm::DatabaseConnection, grace: i64) {
        let mut policy: Parameters::ActiveModel = Parameters::Entity::get(db).await.unwrap().into();
        policy.ticket_approval_grace_seconds = Set(grace);
        policy.ticket_max_duration_seconds = Set(None);
        policy.update(db).await.unwrap();
    }

    #[tokio::test]
    async fn an_overflowing_grace_does_not_panic_the_sweep_or_activation() {
        let (db, config, user_id, _) = fixture().await;
        set_grace(&db, i64::MAX).await;
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: Some(600),
                valid_from: None,
                valid_until: None,
                timezone: None,
                schedule: None,
                description: "huge grace".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 0);
        assert_eq!(
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .status,
            TicketRequestStatus::Approved
        );
        assert!(
            activate_ticket_request(&db, created.request.id, user_id)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn an_overflowing_duration_is_rejected_at_activation() {
        let (db, config, user_id, _) = fixture().await;
        set_grace(&db, 3600).await;
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: Some(600),
                valid_from: None,
                valid_until: None,
                timezone: None,
                schedule: None,
                description: "huge duration".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        let mut row: TicketRequest::ActiveModel =
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .into();
        row.requested_duration_seconds = Set(Some(i64::MAX));
        row.update(&db).await.unwrap();
        let rejected = activate_ticket_request(&db, created.request.id, user_id).await;
        assert!(rejected.is_err());
        if let Err(error) = rejected {
            assert!(error.to_string().contains("out of range"));
        }
    }

    async fn pending_duration_request(
        db: &sea_orm::DatabaseConnection,
        config: &Arc<ConfigProviderEnum>,
        user_id: UserId,
    ) -> Uuid {
        let created = create_ticket_request(
            db,
            config,
            params(
                user_id,
                ResolvedWindow {
                    valid_from: None,
                    valid_until: None,
                    duration_seconds: Some(600),
                    timezone: None,
                    schedule: None,
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(created.request.status, TicketRequestStatus::Pending);
        assert!(created.request.ticket_id.is_none());
        created.request.id
    }

    async fn ticket_rows(db: &sea_orm::DatabaseConnection) -> usize {
        Ticket::Entity::find().all(db).await.unwrap().len()
    }

    /// `Some` is the admin API's 200 and `None` is its 404. The gate holds both
    /// callers after they have seen Pending, the window an unconditional update
    /// used to let both of them win.
    async fn join_at_the_pending_write<T>(
        first: impl std::future::Future<Output = T>,
        second: impl std::future::Future<Output = T>,
    ) -> (T, T) {
        let gate = Arc::new(tokio::sync::Barrier::new(2));
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::PENDING_TRANSITION_GATE.scope(gate, async move { tokio::join!(first, second) }),
        )
        .await
        .expect("pending-transition race did not finish")
    }

    #[tokio::test]
    async fn concurrent_approve_and_deny_let_exactly_one_win() {
        let (db, config, user_id, _) = fixture().await;
        let request_id = pending_duration_request(&db, &config, user_id).await;
        let approver = UserId(Uuid::new_v4());
        let denier = UserId(Uuid::new_v4());

        let (approved, denied) = join_at_the_pending_write(
            approve_ticket_request(&db, request_id, Some(approver)),
            deny_ticket_request(&db, request_id, Some(denier), Some("no".into())),
        )
        .await;
        let approved = approved.expect("approve query");
        let denied = denied.expect("deny query");
        assert_eq!(
            u8::from(approved.is_some()) + u8::from(denied.is_some()),
            1,
            "exactly one of approve and deny succeeds"
        );

        let row = TicketRequest::Entity::find_by_id(request_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ticket_rows(&db).await, 0);

        if let Some(winner) = approved {
            assert!(denied.is_none());
            assert_eq!(winner, row);
            assert_eq!(row.status, TicketRequestStatus::Approved);
            assert_eq!(row.resolved_by_user_id, Some(approver));
            assert!(row.deny_reason.is_none());
            let activated = activate_ticket_request(&db, request_id, user_id)
                .await
                .expect("the winning approval can be activated");
            assert!(activated.request.ticket_id.is_some());
            assert_eq!(ticket_rows(&db).await, 1);
            assert!(matches!(
                activate_ticket_request(&db, request_id, user_id).await,
                Err(ActivateTicketRequestError::AlreadyActivated)
            ));
            assert_eq!(ticket_rows(&db).await, 1);
        } else {
            let winner = denied.expect("the deny won");
            assert_eq!(winner, row);
            assert_eq!(row.status, TicketRequestStatus::Denied);
            assert_eq!(row.resolved_by_user_id, Some(denier));
            assert_eq!(row.deny_reason.as_deref(), Some("no"));
            assert!(matches!(
                activate_ticket_request(&db, request_id, user_id).await,
                Err(ActivateTicketRequestError::NotFound)
            ));
            assert_eq!(ticket_rows(&db).await, 0);
        }
    }

    #[tokio::test]
    async fn concurrent_approves_let_exactly_one_win_and_mint_one_ticket() {
        let (db, config, user_id, _) = fixture().await;
        let request_id = pending_duration_request(&db, &config, user_id).await;
        let first_admin = UserId(Uuid::new_v4());
        let second_admin = UserId(Uuid::new_v4());

        let (first, second) = join_at_the_pending_write(
            approve_ticket_request(&db, request_id, Some(first_admin)),
            approve_ticket_request(&db, request_id, Some(second_admin)),
        )
        .await;
        let first = first.expect("first approve query");
        let second = second.expect("second approve query");
        assert_eq!(u8::from(first.is_some()) + u8::from(second.is_some()), 1);

        let row = TicketRequest::Entity::find_by_id(request_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let winner = first.xor(second).expect("one approval");
        assert_eq!(winner, row);
        assert_eq!(row.status, TicketRequestStatus::Approved);
        assert!(row.deny_reason.is_none());
        assert!(row.resolved_at.is_some());
        assert!(
            row.resolved_by_user_id == Some(first_admin)
                || row.resolved_by_user_id == Some(second_admin)
        );
        assert_eq!(ticket_rows(&db).await, 0);

        activate_ticket_request(&db, request_id, user_id)
            .await
            .expect("the winning approval can be activated");
        assert_eq!(ticket_rows(&db).await, 1);
        assert!(matches!(
            activate_ticket_request(&db, request_id, user_id).await,
            Err(ActivateTicketRequestError::AlreadyActivated)
        ));
        assert_eq!(ticket_rows(&db).await, 1);
    }

    /// Fixed US Eastern offset from the live request, not the IANA zone, so the
    /// test does not depend on whether the civil date is EST or EDT.
    fn at_eastern(instant: OffsetDateTime) -> OffsetDateTime {
        instant.to_offset(UtcOffset::from_hms(-5, 0, 0).unwrap())
    }

    fn at_offset(instant: OffsetDateTime, hours: i8, minutes: i8) -> OffsetDateTime {
        instant.to_offset(UtcOffset::from_hms(hours, minutes, 0).unwrap())
    }

    fn as_utc_text(instant: OffsetDateTime) -> String {
        instant.to_offset(UtcOffset::UTC).format(&Rfc3339).unwrap()
    }

    /// What SQLite's bare `<` does with the stored text, next to `unixepoch`.
    async fn stored_until_compared_with_now(
        db: &sea_orm::DatabaseConnection,
    ) -> (String, i64, i64) {
        let now = OffsetDateTime::now_utc().format(&Rfc3339).unwrap();
        let sql = format!(
            "SELECT CAST(valid_until AS TEXT), \
             valid_until < '{now}', \
             unixepoch(valid_until) < unixepoch('{now}') \
             FROM ticket_requests"
        );
        let row = db
            .query_one_raw(Statement::from_string(DatabaseBackend::Sqlite, sql))
            .await
            .unwrap()
            .unwrap();
        let stored: String = row.try_get_by_index(0).unwrap();
        let text_lt: i64 = row.try_get_by_index(1).unwrap();
        let instant_lt: i64 = row.try_get_by_index(2).unwrap();
        (stored, text_lt, instant_lt)
    }

    /// The live failure: approved at 17:06 ET for a next-morning 07:00–10:00 ET
    /// window, then expired at 10:00:05 UTC. `10:00-05:00` compared as text is
    /// already less than `10:00Z`, five hours before the real end (15:00Z).
    /// `now` here sits on the wall-clock-as-UTC instant and before the true end.
    #[tokio::test]
    async fn offset_window_approved_hours_early_stays_valid_until_the_true_end() {
        let (db, config, user_id, _) = fixture().await;
        let now = OffsetDateTime::now_utc();
        // True start is four hours out. True end is five hours out, so its
        // Eastern wall clock is `now` read as UTC.
        let from = at_eastern(now + Duration::hours(4));
        let until = at_eastern(now + Duration::hours(5));
        assert_eq!(
            until.unix_timestamp(),
            (now + Duration::hours(5)).unix_timestamp()
        );
        assert_eq!(until.hour(), now.hour());
        assert_eq!(until.minute(), now.minute());
        assert_eq!(until.offset().whole_hours(), -5);

        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(from),
                valid_until: Some(until),
                timezone: Some("America/New_York".into()),
                schedule: None,
                description: "saturday window".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(created.request.status, TicketRequestStatus::Pending);
        assert!(created.request.requested_duration_seconds.is_none());
        assert_eq!(
            created.request.timezone.as_deref(),
            Some("America/New_York")
        );
        assert_eq!(
            created.request.valid_from.unwrap().unix_timestamp(),
            from.unix_timestamp()
        );
        assert_eq!(
            created.request.valid_until.unwrap().unix_timestamp(),
            until.unix_timestamp()
        );
        assert_eq!(created.request.valid_from.unwrap().offset(), UtcOffset::UTC);
        assert_eq!(
            created.request.valid_until.unwrap().offset(),
            UtcOffset::UTC
        );

        let (stored, text_lt, instant_lt) = stored_until_compared_with_now(&db).await;
        let stored_as_utc = as_utc_text(until);
        assert_eq!(stored, stored_as_utc, "{stored}");
        assert!(
            stored.ends_with('Z'),
            "writes are normalised to UTC, got {stored}"
        );
        assert_eq!(text_lt, 0, "a UTC write is not expired by text order");
        assert_eq!(instant_lt, 0, "the true end is still five hours away");

        let approved = approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approved.status, TicketRequestStatus::Approved);
        let mut row: TicketRequest::ActiveModel = approved.into();
        // Older than the fixture's one-hour grace. Grace must not apply.
        row.resolved_at = Set(Some(OffsetDateTime::now_utc() - Duration::hours(48)));
        row.update(&db).await.unwrap();

        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 0);
        let still = TicketRequest::Entity::find_by_id(created.request.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(still.status, TicketRequestStatus::Approved);
        assert!(still.ticket_id.is_none());

        let activated = activate_ticket_request(&db, created.request.id, user_id)
            .await
            .unwrap();
        let ticket = Ticket::Entity::find_by_id(activated.request.ticket_id.unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ticket.valid_from.unwrap().unix_timestamp(),
            from.unix_timestamp()
        );
        assert_eq!(
            ticket.expiry.unwrap().unix_timestamp(),
            until.unix_timestamp()
        );
        assert_eq!(ticket.valid_from.unwrap().offset(), UtcOffset::UTC);
        let access = ticket.access();
        assert_eq!(
            access.denial(OffsetDateTime::now_utc()),
            Some(AccessDenial::OutsideWindow),
            "before the window the credential exists but is not usable"
        );
        assert!(access.denial(from).is_none(), "usable at window start");
        assert!(
            access.denial(until).is_none(),
            "the end instant itself is still inside"
        );
        assert_eq!(
            access.denial(until + Duration::seconds(1)),
            Some(AccessDenial::OutsideWindow),
            "expires at the true window end"
        );
    }

    #[tokio::test]
    async fn offset_window_expires_once_the_true_end_has_passed() {
        let (db, config, user_id, _) = fixture().await;
        let now = OffsetDateTime::now_utc();
        let created = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(at_eastern(now + Duration::hours(1))),
                valid_until: Some(at_eastern(now + Duration::hours(2))),
                timezone: Some("America/New_York".into()),
                schedule: None,
                description: "will close".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();

        let closed = at_eastern(OffsetDateTime::now_utc() - Duration::seconds(30));
        let mut row: TicketRequest::ActiveModel =
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .into();
        row.valid_from = Set(Some(at_eastern(closed - Duration::hours(1))));
        row.valid_until = Set(Some(closed));
        row.update(&db).await.unwrap();
        let stored = TicketRequest::Entity::find_by_id(created.request.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.valid_until.unwrap().offset().whole_hours(), 0);
        assert!(stored.valid_until.unwrap() < OffsetDateTime::now_utc());

        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 1);
        assert_eq!(
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .status,
            TicketRequestStatus::Expired
        );
        assert!(
            activate_ticket_request(&db, created.request.id, user_id)
                .await
                .is_err()
        );
    }

    /// Grace still retires an unused duration-only approval, and the same sweep
    /// leaves a scheduled approval alone even when its approval is older than
    /// the grace period.
    #[tokio::test]
    async fn duration_only_grace_still_expires_and_spares_a_future_offset_window() {
        let (db, config, user_id, _) = fixture().await;
        let now = OffsetDateTime::now_utc();
        let windowed = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(at_eastern(now + Duration::hours(4))),
                valid_until: Some(at_eastern(now + Duration::hours(5))),
                timezone: Some("America/New_York".into()),
                schedule: None,
                description: "scheduled".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, windowed.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();

        let duration = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: Some(600),
                valid_from: None,
                valid_until: None,
                timezone: None,
                schedule: None,
                description: "duration only".into(),
            },
        )
        .await
        .unwrap();
        assert!(duration.request.valid_until.is_none());
        approve_ticket_request(&db, duration.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();

        let stale = OffsetDateTime::now_utc() - Duration::hours(48);
        for id in [windowed.request.id, duration.request.id] {
            let mut row: TicketRequest::ActiveModel = TicketRequest::Entity::find_by_id(id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .into();
            row.resolved_at = Set(Some(stale));
            row.update(&db).await.unwrap();
        }

        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 1);
        assert_eq!(
            TicketRequest::Entity::find_by_id(duration.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .status,
            TicketRequestStatus::Expired
        );
        let scheduled = TicketRequest::Entity::find_by_id(windowed.request.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(scheduled.status, TicketRequestStatus::Approved);
        assert!(scheduled.ticket_id.is_none());
    }

    /// Ticket expiry uses the same comparison as the request sweep. A session
    /// admitted by an offset-bearing ticket must not be closed while the true
    /// end is still in the future.
    #[tokio::test]
    async fn offset_ticket_expiry_matches_the_instant_not_the_wall_clock() {
        let (db, _, _, _) = fixture().await;
        let now = OffsetDateTime::now_utc();
        let future = crate::approvals::tests::seed_ticket(
            &db,
            None,
            Some(at_eastern(now + Duration::hours(5))),
        )
        .await;
        let past =
            crate::approvals::tests::seed_ticket(&db, None, Some(now - Duration::minutes(1))).await;

        let stmt = Ticket::Entity::find()
            .filter(crate::db::instant_before(
                db.get_database_backend(),
                sea_orm::sea_query::Expr::col(Ticket::Column::Expiry),
                OffsetDateTime::now_utc(),
            ))
            .build(DatabaseBackend::Sqlite);
        assert!(
            stmt.sql.contains("unixepoch"),
            "sqlite must not compare the expiry text, got {}",
            stmt.sql
        );

        let expired: Vec<Uuid> = Ticket::Entity::find()
            .filter(crate::db::instant_before(
                db.get_database_backend(),
                sea_orm::sea_query::Expr::col(Ticket::Column::Expiry),
                OffsetDateTime::now_utc(),
            ))
            .all(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|ticket| ticket.id)
            .collect();
        assert_eq!(expired, vec![past]);
        assert_ne!(future, past);
    }

    async fn write_column_text(db: &sea_orm::DatabaseConnection, sql_prefix: &str, text: &str) {
        db.execute_unprepared(&format!("{sql_prefix} '{text}'"))
            .await
            .unwrap();
    }

    /// Rows already on disk keep their offset. `-05:00` would expire early under
    /// text order; `+05:30` would expire late. `unixepoch` truncates to a whole
    /// second, so these windows sit hours away from `now`, not inside that second.
    #[tokio::test]
    async fn legacy_offsets_malformed_text_and_api_token_and_role_expiry() {
        use warpgate_db_entities::{ApiToken, Role, UserRoleAssignment};

        let (db, config, user_id, _) = fixture().await;
        let version: String = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT sqlite_version()".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get_by_index(0)
            .unwrap();
        let mut parts = version.split('.');
        let major: u32 = parts.next().unwrap().parse().unwrap();
        let minor: u32 = parts.next().unwrap().parse().unwrap();
        assert!(
            major > 3 || (major == 3 && minor >= 38),
            "unixepoch needs SQLite 3.38 or newer, linked {version}"
        );
        eprintln!("linked sqlite {version}");

        let now = OffsetDateTime::now_utc();
        let eastern = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(at_eastern(now + Duration::hours(4))),
                valid_until: Some(at_eastern(now + Duration::hours(5))),
                timezone: Some("America/New_York".into()),
                schedule: None,
                description: "legacy eastern".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, eastern.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        // Put the pre-normalisation text back, the shape neil2 already stored.
        let eastern_text = at_eastern(now + Duration::hours(5))
            .format(&Rfc3339)
            .unwrap();
        write_column_text(
            &db,
            "UPDATE ticket_requests SET valid_until =",
            &eastern_text,
        )
        .await;
        let (stored, text_lt, instant_lt) = stored_until_compared_with_now(&db).await;
        assert!(stored.contains("-05:00"), "{stored}");
        assert_eq!(text_lt, 1, "text order would expire the eastern window now");
        assert_eq!(instant_lt, 0);
        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 0);

        // +05:30 whose real end is an hour ago. Its wall clock is still ahead of
        // UTC, so text order would leave it approved.
        let india = at_offset(now - Duration::hours(1), 5, 30);
        write_column_text(
            &db,
            "UPDATE ticket_requests SET valid_until =",
            &india.format(&Rfc3339).unwrap(),
        )
        .await;
        let (stored, text_lt, instant_lt) = stored_until_compared_with_now(&db).await;
        assert!(stored.contains("+05:30"), "{stored}");
        assert_eq!(
            text_lt, 0,
            "text order would keep a +05:30 window that has ended"
        );
        assert_eq!(instant_lt, 1);
        assert_eq!(expire_lapsed_ticket_requests(&db).await.unwrap(), 1);

        // A fresh Z window, then garbage text, which must fail closed.
        let fresh = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(now + Duration::hours(1)),
                valid_until: Some(now + Duration::hours(2)),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "zulu".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, fresh.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        write_column_text(
            &db,
            "UPDATE ticket_requests SET valid_until =",
            "not-a-timestamp",
        )
        .await;
        // The eastern row is already expired; this one must join it.
        // The row cannot be loaded through the ORM: its timestamp does not decode.
        assert!(expire_lapsed_ticket_requests(&db).await.unwrap() >= 1);
        let status: String = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT status FROM ticket_requests WHERE description = 'zulu'".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get_by_index(0)
            .unwrap();
        assert_eq!(status, "expired");

        let open_ended = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: Some(600),
                valid_from: None,
                valid_until: None,
                timezone: None,
                schedule: None,
                description: "no end".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, open_ended.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            TicketRequest::Entity::find_by_id(open_ended.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .status,
            TicketRequestStatus::Approved,
            "a null end is not an unreadable timestamp"
        );

        // Session close: +05:30 already ended, -05:00 still open, garbage closed.
        let future =
            crate::approvals::tests::seed_ticket(&db, None, Some(now + Duration::hours(5))).await;
        let late =
            crate::approvals::tests::seed_ticket(&db, None, Some(now + Duration::hours(5))).await;
        let garbage =
            crate::approvals::tests::seed_ticket(&db, None, Some(now + Duration::hours(5))).await;
        stamp_ticket(
            &db,
            future,
            &at_eastern(now + Duration::hours(5))
                .format(&Rfc3339)
                .unwrap(),
        )
        .await;
        stamp_ticket(
            &db,
            late,
            &at_offset(now - Duration::hours(1), 5, 30)
                .format(&Rfc3339)
                .unwrap(),
        )
        .await;
        stamp_ticket(&db, garbage, "not-a-timestamp").await;
        let expired = expired_ticket_ids(&db).await;
        assert!(!expired.contains(&future), "eastern window is still open");
        assert!(expired.contains(&late), "+05:30 window has ended");
        assert!(
            expired.contains(&garbage),
            "unreadable expiry closes the session"
        );

        // Retention keeps a still-open offset and drops garbage.
        let kept = retained_ticket_ids(&db).await;
        assert!(kept.contains(&future));
        assert!(!kept.contains(&garbage));
        assert!(!kept.contains(&late));

        // API token: a +05:30 expiry an hour ago must not validate.
        let token_id = Uuid::new_v4();
        ApiToken::ActiveModel {
            id: Set(token_id),
            user_id: Set(user_id),
            label: Set("nova".into()),
            secret_hash: Set("hash".into()),
            created: Set(now),
            expiry: Set(at_offset(now + Duration::hours(2), 5, 30)),
        }
        .insert(&db)
        .await
        .unwrap();
        let stored_expiry: String = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT expiry FROM api_tokens".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get_by_index(0)
            .unwrap();
        assert!(stored_expiry.ends_with('Z'), "{stored_expiry}");
        stamp_api_token(
            &db,
            &at_offset(now - Duration::hours(1), 5, 30)
                .format(&Rfc3339)
                .unwrap(),
        )
        .await;
        assert!(
            live_api_tokens(&db).await.is_empty(),
            "a +05:30 expiry in the past must not stay valid"
        );
        stamp_api_token(
            &db,
            &at_eastern(now + Duration::hours(3))
                .format(&Rfc3339)
                .unwrap(),
        )
        .await;
        assert_eq!(live_api_tokens(&db).await, vec![token_id]);

        let role_id = warpgate_common::RoleId(Uuid::new_v4());
        Role::ActiveModel {
            id: Set(role_id),
            name: Set("ops".into()),
            description: Set(String::new()),
            is_default: Set(false),
            provider: Set(None),
        }
        .insert(&db)
        .await
        .unwrap();
        UserRoleAssignment::ActiveModel {
            user_id: Set(user_id),
            role_id: Set(role_id),
            granted_at: Set(Some(now)),
            expires_at: Set(Some(at_offset(now - Duration::hours(2), 5, 30))),
            revoked_at: Set(None),
        }
        .insert(&db)
        .await
        .unwrap();
        // before_save stored UTC, which is already in the past, so it is inactive.
        assert!(
            UserRoleAssignment::Entity::find_active()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        // Restore a +05:30 text whose wall clock is still in the future.
        db.execute_unprepared(&format!(
            "UPDATE user_roles SET expires_at = '{}'",
            at_offset(now - Duration::hours(2), 5, 30)
                .format(&Rfc3339)
                .unwrap()
        ))
        .await
        .unwrap();
        let row = UserRoleAssignment::Entity::find()
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert!(row.expired(), "the loaded instant is in the past");
        assert!(
            UserRoleAssignment::Entity::find_active()
                .all(&db)
                .await
                .unwrap()
                .is_empty(),
            "SQL must agree with Model::expired"
        );
    }

    /// GET of the list used to 500 when one `valid_until` was not a timestamp.
    /// The row is still returned, the bad field is omitted, and the sweep
    /// still expires it. The stored text is not rewritten.
    #[tokio::test]
    async fn unreadable_valid_until_is_omitted_from_the_list_and_still_expires() {
        let (db, config, user_id, _) = fixture().await;
        let now = OffsetDateTime::now_utc();
        let good = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(now - Duration::hours(1)),
                valid_until: Some(now + Duration::hours(2)),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "readable".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, good.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        let bad = create_ticket_request(
            &db,
            &config,
            CreateTicketRequestParams {
                user_id,
                username: "alice".into(),
                target_name: "web".into(),
                duration_seconds: None,
                valid_from: Some(now - Duration::hours(1)),
                valid_until: Some(now + Duration::hours(2)),
                timezone: Some("UTC".into()),
                schedule: None,
                description: "garbage".into(),
            },
        )
        .await
        .unwrap();
        approve_ticket_request(&db, bad.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        db.execute_unprepared(
            "UPDATE ticket_requests SET valid_until = 'not-a-timestamp' WHERE description = 'garbage'",
        )
        .await
        .unwrap();

        let listed = list_ticket_requests(&db, None).await.unwrap();
        let listed_bad = listed.iter().find(|row| row.id == bad.request.id).unwrap();
        assert!(listed_bad.valid_until.is_none());
        assert_eq!(listed_bad.status, TicketRequestStatus::Approved);
        let listed_good = listed.iter().find(|row| row.id == good.request.id).unwrap();
        assert!(listed_good.valid_until.is_some());

        let mine = list_user_ticket_requests(&db, user_id).await.unwrap();
        assert!(
            mine.iter()
                .any(|row| row.id == bad.request.id && row.valid_until.is_none())
        );
        let one = load_ticket_request(&db, bad.request.id)
            .await
            .unwrap()
            .unwrap();
        assert!(one.valid_until.is_none());

        let stored: String = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT valid_until FROM ticket_requests WHERE description = 'garbage'".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get_by_index(0)
            .unwrap();
        assert_eq!(stored, "not-a-timestamp");

        assert!(expire_lapsed_ticket_requests(&db).await.unwrap() >= 1);
        let status: String = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT status FROM ticket_requests WHERE description = 'garbage'".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get_by_index(0)
            .unwrap();
        assert_eq!(status, "expired");
        let good_status = TicketRequest::Entity::find_by_id(good.request.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .status;
        assert_eq!(good_status, TicketRequestStatus::Approved);
    }

    async fn stamp_ticket(db: &sea_orm::DatabaseConnection, id: Uuid, text: &str) {
        Ticket::Entity::update_many()
            .col_expr(
                Ticket::Column::Expiry,
                sea_orm::sea_query::Expr::cust_with_values("?", [text.to_owned()]),
            )
            .filter(Ticket::Column::Id.eq(id))
            .exec(db)
            .await
            .unwrap();
    }

    async fn expired_ticket_ids(db: &sea_orm::DatabaseConnection) -> Vec<Uuid> {
        // Raw id-only query: a malformed expiry cannot be decoded by the ORM,
        // and that is the row this predicate is supposed to select.
        let now = OffsetDateTime::now_utc().format(&Rfc3339).unwrap();
        db.query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            r#"SELECT id FROM tickets
               WHERE (expiry IS NOT NULL AND unixepoch(expiry) IS NULL)
                  OR unixepoch(expiry) < unixepoch(?)"#,
            [now.into()],
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.try_get_by_index::<Uuid>(0).unwrap())
        .collect()
    }

    async fn retained_ticket_ids(db: &sea_orm::DatabaseConnection) -> Vec<Uuid> {
        let now = OffsetDateTime::now_utc().format(&Rfc3339).unwrap();
        db.query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            r#"SELECT id FROM tickets
               WHERE expiry IS NULL
                  OR (unixepoch(expiry) IS NOT NULL AND unixepoch(expiry) > unixepoch(?))"#,
            [now.into()],
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.try_get_by_index::<Uuid>(0).unwrap())
        .collect()
    }

    async fn stamp_api_token(db: &sea_orm::DatabaseConnection, text: &str) {
        warpgate_db_entities::ApiToken::Entity::update_many()
            .col_expr(
                warpgate_db_entities::ApiToken::Column::Expiry,
                sea_orm::sea_query::Expr::cust_with_values("?", [text.to_owned()]),
            )
            .exec(db)
            .await
            .unwrap();
    }

    async fn live_api_tokens(db: &sea_orm::DatabaseConnection) -> Vec<Uuid> {
        warpgate_db_entities::ApiToken::Entity::find()
            .filter(crate::db::instant_after(
                db.get_database_backend(),
                sea_orm::sea_query::Expr::col(warpgate_db_entities::ApiToken::Column::Expiry),
                OffsetDateTime::now_utc(),
            ))
            .all(db)
            .await
            .unwrap()
            .into_iter()
            .map(|token| token.id)
            .collect()
    }
}
