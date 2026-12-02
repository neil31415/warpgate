use std::collections::{HashMap, HashSet};

use poem_openapi::Object;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;
use warpgate_common::{RoleId, TargetId, UserId, WarpgateError, WeeklySchedule};
use warpgate_db_entities::TicketRequest::TicketRequestStatus;
use warpgate_db_entities::{Role, Target, TicketRequest, User};

/// ticket request with resolved username and target name
#[derive(Debug, Clone, Serialize, Object)]
#[oai(rename = "TicketRequest")]
pub struct TicketRequestDetails {
    pub id: Uuid,
    pub user_id: UserId,
    /// Empty if the user has been deleted
    pub username: Option<String>,
    pub target_id: TargetId,
    /// Empty if the target has been deleted
    pub target_name: Option<String>,
    pub requested_duration_seconds: Option<i64>,
    pub valid_from: Option<OffsetDateTime>,
    pub valid_until: Option<OffsetDateTime>,
    pub timezone: Option<String>,
    pub schedule: Option<WeeklySchedule>,
    pub role_id: Option<RoleId>,
    /// Empty when the role has been deleted.
    pub role_name: Option<String>,
    pub description: String,
    pub status: TicketRequestStatus,
    pub resolved_by_user_id: Option<UserId>,
    pub resolved_by_username: Option<String>,
    pub ticket_id: Option<Uuid>,
    pub created: OffsetDateTime,
    pub resolved_at: Option<OffsetDateTime>,
    pub deny_reason: Option<String>,
}

pub async fn batch_resolve_ticket_request_names(
    db: &DatabaseConnection,
    requests: Vec<TicketRequest::Model>,
) -> Result<Vec<TicketRequestDetails>, WarpgateError> {
    if requests.is_empty() {
        return Ok(vec![]);
    }

    let user_ids: HashSet<UserId> = requests
        .iter()
        .flat_map(|r| [Some(r.user_id), r.resolved_by_user_id])
        .flatten()
        .collect();
    let target_ids: HashSet<TargetId> = requests.iter().map(|r| r.target_id).collect();
    let role_ids: HashSet<RoleId> = requests.iter().filter_map(|r| r.role_id).collect();

    let usernames: HashMap<UserId, String> = User::Entity::find()
        .filter(User::Column::Id.is_in(user_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|u| (u.id, u.username))
        .collect();
    let role_names: HashMap<RoleId, String> = if role_ids.is_empty() {
        HashMap::new()
    } else {
        Role::Entity::find()
            .filter(Role::Column::Id.is_in(role_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|role| (role.id, role.name))
            .collect()
    };
    let target_names: HashMap<TargetId, String> = Target::Entity::find()
        .filter(Target::Column::Id.is_in(target_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|t| (t.id, t.name))
        .collect();

    Ok(requests
        .into_iter()
        .map(|r| TicketRequestDetails {
            username: usernames.get(&r.user_id).cloned(),
            target_name: target_names.get(&r.target_id).cloned(),
            id: r.id,
            user_id: r.user_id,
            target_id: r.target_id,
            requested_duration_seconds: r.requested_duration_seconds,
            valid_from: r.valid_from,
            valid_until: r.valid_until,
            timezone: r.timezone,
            schedule: r.schedule,
            role_name: r.role_id.and_then(|id| role_names.get(&id).cloned()),
            role_id: r.role_id,
            description: r.description,
            status: r.status,
            resolved_by_username: r
                .resolved_by_user_id
                .and_then(|id| usernames.get(&id).cloned()),
            resolved_by_user_id: r.resolved_by_user_id,
            ticket_id: r.ticket_id,
            created: r.created,
            resolved_at: r.resolved_at,
            deny_reason: r.deny_reason,
        })
        .collect())
}
