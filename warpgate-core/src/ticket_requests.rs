use std::sync::Arc;

use anyhow::anyhow;
use sea_orm::ActiveValue::Set;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder,
};
use time::{Duration, OffsetDateTime};
use tracing::*;
use uuid::Uuid;
use warpgate_common::helpers::hash::{generate_ticket_secret, hash_secret};
use warpgate_common::{
    RoleId, Secret, TargetId, UserId, WarpgateError, WeeklySchedule, WindowLimits, WindowRequest,
    approval_lapsed, resolve_window,
};
use warpgate_db_entities::Ticket::TicketOrigin;
use warpgate_db_entities::TicketRequest::TicketRequestStatus;
use warpgate_db_entities::{Parameters, Role, Target, Ticket, TicketRequest, begin_write};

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
    /// Limits the ticket to one role. The requester must hold it now.
    pub role_id: Option<RoleId>,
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
    let window = resolve_window(
        WindowRequest {
            duration_seconds: params.duration_seconds,
            valid_from: params.valid_from,
            valid_until: params.valid_until,
            timezone: params.timezone,
            schedule: params.schedule,
        },
        &WindowLimits {
            max_duration_seconds: max_duration,
            max_schedule_length_seconds: policy.ticket_max_schedule_length_seconds,
            now: OffsetDateTime::now_utc(),
            cap_expiry_only: true,
        },
    )
    .map_err(CreateTicketRequestError::InvalidInput)?;

    if let Some(role_id) = params.role_id {
        ensure_role_grant(db_conn, role_id, target.id, Some(params.user_id))
            .await
            .map_err(|error| match error {
                WarpgateError::InvalidRequest(message) => {
                    CreateTicketRequestError::InvalidInput(message)
                }
                other => CreateTicketRequestError::Internal(other),
            })?;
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
            NewSelfServiceTicket {
                user_id: params.user_id,
                target_id: target.id,
                window: window.clone(),
                uses: effective_uses,
                description: &params.description,
                origin: TicketOrigin::RoleAccess,
                role_id: params.role_id,
                // Auto-approval mints the credential immediately, so a duration
                // with no fixed end starts now.
                activate_at: OffsetDateTime::now_utc(),
            },
        )
        .await?;

        let request_id = Uuid::new_v4();
        let request = request_model(
            request_id,
            params.user_id,
            target.id,
            &window,
            params.role_id,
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
            params.role_id,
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

struct NewSelfServiceTicket<'a> {
    user_id: UserId,
    target_id: TargetId,
    window: warpgate_common::ResolvedWindow,
    uses: Option<i16>,
    description: &'a str,
    origin: TicketOrigin,
    role_id: Option<RoleId>,
    /// When a duration has no fixed end, the ticket expires this long after
    /// `activate_at`. Absolute windows ignore it.
    activate_at: OffsetDateTime,
}

#[allow(clippy::too_many_arguments)]
fn request_model(
    id: Uuid,
    user_id: UserId,
    target_id: TargetId,
    window: &warpgate_common::ResolvedWindow,
    role_id: Option<RoleId>,
    description: String,
    status: TicketRequestStatus,
    resolved_by: Option<UserId>,
    ticket_id: Option<Uuid>,
    resolved_at: Option<OffsetDateTime>,
) -> TicketRequest::ActiveModel {
    let now = OffsetDateTime::now_utc();
    TicketRequest::ActiveModel {
        id: Set(id),
        user_id: Set(user_id),
        target_id: Set(target_id),
        requested_duration_seconds: Set(window.duration_seconds),
        valid_from: Set(window.valid_from),
        valid_until: Set(window.valid_until),
        timezone: Set(window.timezone.clone()),
        schedule: Set(window.schedule.clone()),
        role_id: Set(role_id),
        description: Set(description),
        status: Set(status),
        resolved_by_user_id: Set(resolved_by),
        ticket_id: Set(ticket_id),
        created: Set(now),
        resolved_at: Set(resolved_at),
        deny_reason: Set(None),
    }
}

/// `user_id` set means the user must hold the role right now (self-service).
/// Admin-issued tickets may name a role the user will be granted later; the
/// role still has to grant the target or the ticket could never succeed.
pub async fn ensure_role_grant(
    db: &impl ConnectionTrait,
    role_id: RoleId,
    target_id: TargetId,
    user_id: Option<UserId>,
) -> Result<(), WarpgateError> {
    let role_exists = Role::Entity::find_by_id(role_id).one(db).await?.is_some();
    if !role_exists {
        return Err(WarpgateError::InvalidRequest("role not found".into()));
    }
    let grants_target = warpgate_db_entities::TargetRoleAssignment::Entity::find()
        .filter(warpgate_db_entities::TargetRoleAssignment::Column::RoleId.eq(role_id))
        .filter(warpgate_db_entities::TargetRoleAssignment::Column::TargetId.eq(target_id))
        .one(db)
        .await?
        .is_some();
    if !grants_target {
        return Err(WarpgateError::InvalidRequest(
            "that role does not grant this target".into(),
        ));
    }
    if let Some(user_id) = user_id {
        let holds = warpgate_db_entities::UserRoleAssignment::Entity::find_active()
            .filter(warpgate_db_entities::UserRoleAssignment::Column::UserId.eq(user_id))
            .filter(warpgate_db_entities::UserRoleAssignment::Column::RoleId.eq(role_id))
            .one(db)
            .await?
            .is_some();
        if !holds {
            return Err(WarpgateError::InvalidRequest(
                "you do not hold that role".into(),
            ));
        }
    }
    Ok(())
}

fn ticket_bounds(
    window: &warpgate_common::ResolvedWindow,
    activate_at: OffsetDateTime,
) -> Result<(Option<OffsetDateTime>, Option<OffsetDateTime>), String> {
    // A fixed end with no start begins when the credential is minted, so the
    // ticket has a real window rather than a legacy open-ended expiry.
    let valid_from = window
        .valid_from
        .or_else(|| window.valid_until.map(|_| activate_at));
    let valid_until = match window.valid_until {
        Some(until) => Some(until),
        None => window
            .duration_seconds
            .map(|duration| {
                activate_at
                    .checked_add(Duration::seconds(duration))
                    .ok_or_else(|| "end time is out of range".to_string())
            })
            .transpose()?,
    };
    Ok((valid_from, valid_until))
}

async fn insert_self_service_ticket(
    db_conn: &impl ConnectionTrait,
    ticket: NewSelfServiceTicket<'_>,
) -> Result<(Uuid, Secret<String>), WarpgateError> {
    let secret = generate_ticket_secret();
    let ticket_id = Uuid::new_v4();
    let (valid_from, expiry) =
        ticket_bounds(&ticket.window, ticket.activate_at).map_err(WarpgateError::InvalidRequest)?;

    let row = Ticket::ActiveModel {
        id: Set(ticket_id),
        secret_hash: Set(hash_secret(secret.expose_secret())),
        user_id: Set(ticket.user_id),
        target_id: Set(ticket.target_id),
        created: Set(OffsetDateTime::now_utc()),
        expiry: Set(expiry),
        valid_from: Set(valid_from),
        schedule: Set(ticket.window.schedule.clone()),
        role_id: Set(ticket.role_id),
        uses_left: Set(ticket.uses),
        description: Set(ticket.description.to_string()),
        origin: Set(ticket.origin),
    };
    row.insert(db_conn).await?;

    Ok((ticket_id, secret))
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

    let now = OffsetDateTime::now_utc();
    if let Some(until) = request.valid_until
        && now > until
    {
        let mut active: TicketRequest::ActiveModel = request.into();
        active.status = Set(TicketRequestStatus::Expired);
        active.update(db_conn).await?;
        return Err(WarpgateError::InvalidRequest(
            "the access window has ended".into(),
        ));
    }

    let mut active: TicketRequest::ActiveModel = request.into();
    active.status = Set(TicketRequestStatus::Approved);
    active.resolved_by_user_id = Set(admin_user_id);
    active.resolved_at = Set(Some(OffsetDateTime::now_utc()));
    let updated = active.update(db_conn).await?;

    info!(
        "Admin {:?} approved ticket request {}",
        admin_user_id, request_id
    );

    Ok(Some(updated))
}

#[derive(Debug, thiserror::Error)]
pub enum ActivateTicketRequestError {
    #[error("ticket request not found")]
    NotFound,
    #[error("ticket request already activated")]
    AlreadyActivated,
    #[error("the requested target no longer exists")]
    TargetGone,
    #[error("the access window has ended")]
    WindowEnded,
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
    let now = OffsetDateTime::now_utc();
    if approval_lapsed(
        request.valid_until,
        request.resolved_at,
        policy.ticket_activation_grace_period_seconds,
        now,
    ) {
        let mut active: TicketRequest::ActiveModel = request.into();
        active.status = Set(TicketRequestStatus::Expired);
        active.update(db_conn).await?;
        return Err(ActivateTicketRequestError::WindowEnded);
    }

    let max_duration = target
        .ticket_max_duration_seconds
        .or(policy.ticket_max_duration_seconds);
    let mut window = warpgate_common::ResolvedWindow {
        duration_seconds: request.requested_duration_seconds,
        valid_from: request.valid_from,
        valid_until: request.valid_until,
        timezone: request.timezone.clone(),
        schedule: request.schedule.clone(),
    };
    let fixed_window =
        window.valid_from.is_some() || window.valid_until.is_some() || window.schedule.is_some();
    if fixed_window {
        // Confirm the approved window still fits the current caps. A fixed
        // end is not silently shortened: the approver already saw it.
        resolve_window(
            WindowRequest {
                // A start plus a duration is stored as both, so the check uses
                // the absolute end the approver saw.
                duration_seconds: if window.valid_until.is_some() {
                    None
                } else {
                    window.duration_seconds
                },
                valid_from: window.valid_from,
                valid_until: window.valid_until,
                timezone: window.timezone.clone(),
                schedule: window.schedule.clone(),
            },
            &WindowLimits {
                max_duration_seconds: max_duration,
                max_schedule_length_seconds: policy.ticket_max_schedule_length_seconds,
                now,
                cap_expiry_only: true,
            },
        )
        .map_err(ActivateTicketRequestError::Rejected)?;
    } else {
        // Duration-only: the clock starts at activation, and a lowered cap
        // shortens the ticket the way it did before windows existed.
        window.duration_seconds = match (window.duration_seconds, max_duration) {
            (Some(duration), Some(max)) => Some(duration.min(max)),
            (Some(duration), None) => Some(duration),
            (None, max) => max,
        };
    }

    if let Some(role_id) = request.role_id {
        ensure_role_grant(db_conn, role_id, request.target_id, Some(user_id))
            .await
            .map_err(|error| match error {
                WarpgateError::InvalidRequest(message) => {
                    ActivateTicketRequestError::Rejected(message)
                }
                other => ActivateTicketRequestError::Internal(other),
            })?;
    }

    let max_uses = target.ticket_max_uses.or(policy.ticket_max_uses);

    // Looked up before minting, so a failure here cannot leave a ticket the user never receives.
    let username = warpgate_db_entities::User::Entity::find_by_id(user_id)
        .one(db_conn)
        .await?
        .map(|user| user.username)
        .unwrap_or_default();

    let txn = begin_write(db_conn).await?;

    let (ticket_id, secret) = insert_self_service_ticket(
        &txn,
        NewSelfServiceTicket {
            user_id: request.user_id,
            target_id: request.target_id,
            window,
            uses: max_uses,
            description: &request.description,
            origin: TicketOrigin::AdminApproved,
            role_id: request.role_id,
            activate_at: now,
        },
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

    let Some(request) = TicketRequest::Entity::find_by_id(request_id)
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Pending))
        .one(db_conn)
        .await?
    else {
        return Ok(None);
    };

    let reason = reason.map(|r| {
        if r.chars().count() > 2000 {
            r.chars().take(2000).collect::<String>()
        } else {
            r
        }
    });

    let mut active: TicketRequest::ActiveModel = request.into();
    active.status = Set(TicketRequestStatus::Denied);
    active.resolved_by_user_id = Set(admin_user_id);
    active.resolved_at = Set(Some(OffsetDateTime::now_utc()));
    active.deny_reason = Set(reason);
    let updated = active.update(db_conn).await?;

    info!(
        "Admin {:?} denied ticket request {}",
        admin_user_id, request_id
    );

    Ok(Some(updated))
}

pub async fn list_ticket_requests(
    db: &sea_orm::DatabaseConnection,
    status_filter: Option<TicketRequestStatus>,
) -> Result<Vec<TicketRequest::Model>, WarpgateError> {
    let db_conn = db;
    let mut query = TicketRequest::Entity::find().order_by_desc(TicketRequest::Column::Created);

    if let Some(status) = status_filter {
        query = query.filter(TicketRequest::Column::Status.eq(status));
    }

    Ok(query.all(db_conn).await?)
}

/// Withdraw an approval that has not been turned into a ticket yet.
pub async fn revoke_ticket_request(
    db: &sea_orm::DatabaseConnection,
    request_id: Uuid,
) -> Result<Option<TicketRequest::Model>, RevokeTicketRequestError> {
    let Some(request) = TicketRequest::Entity::find_by_id(request_id)
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Approved))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    if request.ticket_id.is_some() {
        return Err(RevokeTicketRequestError::AlreadyActivated);
    }
    let mut active: TicketRequest::ActiveModel = request.into();
    active.status = Set(TicketRequestStatus::Revoked);
    let updated = active.update(db).await?;
    info!("Revoked unactivated ticket request {request_id}");
    Ok(Some(updated))
}

#[derive(Debug, thiserror::Error)]
pub enum RevokeTicketRequestError {
    #[error("ticket request already activated")]
    AlreadyActivated,
    #[error(transparent)]
    Internal(#[from] WarpgateError),
}

impl From<sea_orm::DbErr> for RevokeTicketRequestError {
    fn from(error: sea_orm::DbErr) -> Self {
        Self::Internal(error.into())
    }
}

/// Marks approved-but-unused requests expired once their window or grace
/// period has passed, and pending requests whose window has already ended.
pub async fn expire_lapsed_ticket_requests(
    db: &sea_orm::DatabaseConnection,
) -> Result<u64, WarpgateError> {
    let policy = Parameters::Entity::get(db).await?;
    let now = OffsetDateTime::now_utc();
    let grace = Duration::seconds(policy.ticket_activation_grace_period_seconds);
    let Some(grace_deadline) = now.checked_sub(grace) else {
        return Ok(0);
    };

    let ended_window = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Expired),
        )
        .filter(
            TicketRequest::Column::Status
                .is_in([TicketRequestStatus::Pending, TicketRequestStatus::Approved]),
        )
        .filter(TicketRequest::Column::TicketId.is_null())
        .filter(TicketRequest::Column::ValidUntil.lt(now))
        .exec(db)
        .await?;

    let grace_elapsed = TicketRequest::Entity::update_many()
        .col_expr(
            TicketRequest::Column::Status,
            Expr::value(TicketRequestStatus::Expired),
        )
        .filter(TicketRequest::Column::Status.eq(TicketRequestStatus::Approved))
        .filter(TicketRequest::Column::TicketId.is_null())
        .filter(TicketRequest::Column::ValidUntil.is_null())
        .filter(
            Condition::any()
                .add(TicketRequest::Column::ResolvedAt.is_null())
                .add(TicketRequest::Column::ResolvedAt.lt(grace_deadline)),
        )
        .exec(db)
        .await?;

    Ok(ended_window.rows_affected + grace_elapsed.rows_affected)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sea_orm::ActiveValue::Set;
    use sea_orm::{ActiveModelTrait, Database, EntityTrait};
    use time::Duration;
    use uuid::Uuid;
    use warpgate_common::{TargetHTTPOptions, TargetId, TargetOptions, Tls, UserId, WarpgateError};
    use warpgate_db_entities::Parameters::{ConfigMigrationValues, set_config_migration_values};
    use warpgate_db_entities::TicketRequest::TicketRequestStatus;
    use warpgate_db_entities::{Parameters, Target, TicketRequest, User};

    use super::*;
    use crate::config_providers::DatabaseConfigProvider;
    use crate::login_protection::LoginProtectionService;
    use crate::{ConfigProviderEnum, TicketDenial, validate_ticket};

    #[cfg(feature = "sqlite")]
    async fn fixture() -> (
        sea_orm::DatabaseConnection,
        Arc<ConfigProviderEnum>,
        LoginProtectionService,
        UserId,
        Target::Model,
    ) {
        set_config_migration_values(ConfigMigrationValues::default());
        let db = Database::connect("sqlite::memory:").await.unwrap();
        warpgate_db_migrations::migrate_database(&db).await.unwrap();
        let login_protection = LoginProtectionService::new(db.clone()).await.unwrap();

        let mut parameters: Parameters::ActiveModel =
            Parameters::Entity::get(&db).await.unwrap().into();
        parameters.ticket_self_service_enabled = Set(true);
        parameters.ticket_auto_approve_existing_access = Set(false);
        parameters.ticket_request_show_all_targets = Set(true);
        parameters.ticket_max_duration_seconds = Set(Some(8 * 3600));
        parameters.update(&db).await.unwrap();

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

        let target_id = TargetId(Uuid::new_v4());
        Target::ActiveModel {
            id: Set(target_id),
            name: Set("web".into()),
            description: Set(String::new()),
            kind: Set(Target::TargetKind::Http),
            options: Set(serde_json::to_value(TargetOptions::Http(TargetHTTPOptions {
                url: "http://target".into(),
                tls: Tls::default(),
                headers: Default::default(),
                external_host: None,
            }))
            .unwrap()),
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
        let target = Target::Entity::find_by_id(target_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();

        let config = Arc::new(DatabaseConfigProvider::new(&db).into());
        (db, config, login_protection, user_id, target)
    }

    fn params(user_id: UserId, window: WindowRequest) -> CreateTicketRequestParams {
        CreateTicketRequestParams {
            user_id,
            username: "alice".into(),
            target_name: "web".into(),
            duration_seconds: window.duration_seconds,
            valid_from: window.valid_from,
            valid_until: window.valid_until,
            timezone: window.timezone,
            schedule: window.schedule,
            role_id: None,
            description: "maintenance".into(),
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn unactivated_approvals_expire_and_can_be_revoked() {
        let (db, config, _login, user_id, _target) = fixture().await;
        let created = create_ticket_request(
            &db,
            &config,
            params(
                user_id,
                WindowRequest {
                    duration_seconds: Some(3600),
                    ..WindowRequest::default()
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(created.request.status, TicketRequestStatus::Pending);
        let approved = approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        assert!(approved.ticket_id.is_none());

        let revoked = revoke_ticket_request(&db, approved.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(revoked.status, TicketRequestStatus::Revoked);
        assert!(
            activate_ticket_request(&db, approved.id, user_id)
                .await
                .is_err()
        );

        let created = create_ticket_request(
            &db,
            &config,
            params(
                user_id,
                WindowRequest {
                    duration_seconds: Some(3600),
                    ..WindowRequest::default()
                },
            ),
        )
        .await
        .unwrap();
        let approved = approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        let mut row: TicketRequest::ActiveModel = TicketRequest::Entity::find_by_id(approved.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.resolved_at = Set(Some(OffsetDateTime::now_utc() - Duration::days(2)));
        row.update(&db).await.unwrap();
        assert!(expire_lapsed_ticket_requests(&db).await.unwrap() >= 1);
        let expired = TicketRequest::Entity::find_by_id(approved.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(expired.status, TicketRequestStatus::Expired);

        let start = OffsetDateTime::now_utc() + Duration::hours(1);
        let created = create_ticket_request(
            &db,
            &config,
            params(
                user_id,
                WindowRequest {
                    valid_from: Some(start),
                    valid_until: Some(start + Duration::hours(1)),
                    timezone: Some("UTC".into()),
                    ..WindowRequest::default()
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(created.request.valid_from, Some(start));
        let mut stored: TicketRequest::ActiveModel =
            TicketRequest::Entity::find_by_id(created.request.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .into();
        stored.valid_until = Set(Some(OffsetDateTime::now_utc() - Duration::minutes(1)));
        stored.update(&db).await.unwrap();
        let error = approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap_err();
        assert!(matches!(error, WarpgateError::InvalidRequest(_)));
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

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn activating_inside_a_future_window_mints_a_ticket_that_rejects_until_it_opens() {
        let (db, config, login_protection, user_id, _target) = fixture().await;
        let start = OffsetDateTime::now_utc() + Duration::hours(1);
        let created = create_ticket_request(
            &db,
            &config,
            params(
                user_id,
                WindowRequest {
                    valid_from: Some(start),
                    duration_seconds: Some(3600),
                    timezone: Some("Europe/Berlin".into()),
                    ..WindowRequest::default()
                },
            ),
        )
        .await
        .unwrap();
        approve_ticket_request(&db, created.request.id, Some(user_id))
            .await
            .unwrap()
            .unwrap();
        let activated = activate_ticket_request(&db, created.request.id, user_id)
            .await
            .unwrap();
        assert!(activated.request.ticket_id.is_some());
        assert_eq!(activated.request.valid_from, Some(start));

        let denied = match validate_ticket(
            &db,
            &login_protection,
            &activated.secret,
            None,
            warpgate_common::Protocol::Http,
        )
        .await
        .unwrap()
        {
            Err(denial) => denial,
            Ok(_) => panic!("ticket was accepted before its window"),
        };
        assert_eq!(denied, TicketDenial::OutsideWindow);
        assert_eq!(
            denied.client_reason(),
            Some(warpgate_common::OUTSIDE_ACCESS_WINDOW)
        );

        // A second activation does not mint another secret.
        assert!(matches!(
            activate_ticket_request(&db, created.request.id, user_id).await,
            Err(ActivateTicketRequestError::AlreadyActivated)
        ));
    }
}
