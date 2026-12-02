use anyhow::Context;
use poem::session::Session;
use poem_openapi::payload::Json;
use poem_openapi::{ApiResponse, Object, OpenApi};
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, ModelTrait, QueryFilter};
use time::OffsetDateTime;
use uuid::Uuid;
use warpgate_common::helpers::hash::{generate_ticket_secret, hash_secret};
use warpgate_common::{
    AdminPermission, RoleId, TargetId, UserId, WarpgateError, WeeklySchedule, WindowLimits,
    WindowRequest, resolve_window,
};
use warpgate_common_http::auth::web_reauth_required;
use warpgate_common_http::errors::bad_request;
use warpgate_core::logging::AuditEvent;
use warpgate_db_entities::{Parameters, Target, Ticket, User};

use super::AdminContext;

pub struct Api;

#[derive(Object)]
#[oai(rename = "Ticket")]
pub struct TicketModel {
    pub id: Uuid,
    pub user_id: UserId,
    pub username: String,
    pub description: String,
    pub target_id: TargetId,
    pub target: String,
    pub uses_left: Option<i16>,
    pub self_service: bool,
    pub expiry: Option<OffsetDateTime>,
    pub valid_from: Option<OffsetDateTime>,
    pub schedule: Option<WeeklySchedule>,
    pub role_id: Option<RoleId>,
    pub created: OffsetDateTime,
}

impl TicketModel {
    async fn from_entity(
        ticket: Ticket::Model,
        db: &sea_orm::DatabaseConnection,
    ) -> Result<Self, WarpgateError> {
        let user = ticket
            .find_related(User::Entity)
            .one(db)
            .await?
            .ok_or_else(|| WarpgateError::InconsistentState("ticket user not found".into()))?;
        let target = ticket
            .find_related(Target::Entity)
            .one(db)
            .await?
            .ok_or_else(|| WarpgateError::InconsistentState("ticket target not found".into()))?;

        Ok(Self {
            id: ticket.id,
            user_id: ticket.user_id,
            username: user.username,
            description: ticket.description,
            target_id: ticket.target_id,
            target: target.name,
            uses_left: ticket.uses_left,
            expiry: ticket.expiry,
            valid_from: ticket.valid_from,
            schedule: ticket.schedule,
            role_id: ticket.role_id,
            created: ticket.created,
            self_service: ticket.origin.is_self_service(),
        })
    }
}

#[derive(ApiResponse)]
enum GetTicketsResponse {
    #[oai(status = 200)]
    Ok(Json<Vec<TicketModel>>),
}

#[derive(Object)]
struct CreateTicketRequest {
    username: Option<String>,
    user_id: Option<UserId>,
    target_id: Option<TargetId>,
    target_name: Option<String>,
    expiry: Option<OffsetDateTime>,
    valid_from: Option<OffsetDateTime>,
    schedule: Option<WeeklySchedule>,
    /// Limits the ticket to this role. The user does not have to hold it yet.
    role_id: Option<RoleId>,
    number_of_uses: Option<i16>,
    description: Option<String>,
}

#[derive(Object)]
struct TicketAndSecret {
    ticket: TicketModel,
    secret: String,
}

#[derive(ApiResponse)]
enum CreateTicketResponse {
    #[oai(status = 201)]
    Created(Json<TicketAndSecret>),

    #[oai(status = 401)]
    ReauthRequired,

    #[oai(status = 400)]
    BadRequest(Json<String>),

    #[oai(status = 404)]
    NotFound,
}

#[OpenApi]
impl Api {
    #[oai(path = "/tickets", method = "get", operation_id = "get_tickets")]
    async fn api_get_all_tickets(
        &self,
        admin: AdminContext,
    ) -> Result<GetTicketsResponse, WarpgateError> {
        use warpgate_db_entities::Ticket;

        let db = &admin.services().db;
        let tickets = Ticket::Entity::find().all(db).await?;
        let tickets = futures::future::join_all(
            tickets
                .into_iter()
                .map(|ticket| TicketModel::from_entity(ticket, db)),
        )
        .await
        .into_iter()
        .collect::<Result<_, _>>()?;
        Ok(GetTicketsResponse::Ok(Json(tickets)))
    }

    #[oai(path = "/tickets", method = "post", operation_id = "create_ticket")]
    async fn api_create_ticket(
        &self,
        session: &Session,
        admin: AdminContext,
        body: Json<CreateTicketRequest>,
    ) -> Result<CreateTicketResponse, WarpgateError> {
        use warpgate_db_entities::Ticket;

        admin.require(AdminPermission::TicketsCreate)?;

        if web_reauth_required(&admin, session).await? {
            return Ok(CreateTicketResponse::ReauthRequired);
        }

        let db = &admin.services().db;

        let Some(user) = (if let Some(user_id) = body.user_id {
            User::Entity::find_by_id(user_id).one(db).await?
        } else if let Some(username) = &body.username {
            User::Entity::find()
                .filter(User::Entity::username_eq_ci(username))
                .one(db)
                .await?
        } else {
            return Ok(CreateTicketResponse::BadRequest(bad_request(
                "user_id or username is required",
            )));
        }) else {
            return Ok(CreateTicketResponse::NotFound);
        };

        let Some(target) = (if let Some(target_id) = body.target_id {
            Target::Entity::find_by_id(target_id).one(db).await?
        } else if let Some(target_name) = &body.target_name {
            Target::Entity::find()
                .filter(Target::Column::Name.eq(target_name.clone()))
                .one(db)
                .await?
        } else {
            return Ok(CreateTicketResponse::BadRequest(bad_request(
                "target_id or target_name is required",
            )));
        }) else {
            return Ok(CreateTicketResponse::NotFound);
        };

        let policy = Parameters::Entity::get(db).await?;
        let max_duration = target
            .ticket_max_duration_seconds
            .or(policy.ticket_max_duration_seconds);
        let timezone = body
            .schedule
            .as_ref()
            .map(|schedule| schedule.timezone.clone())
            .or_else(|| body.valid_from.map(|_| "UTC".to_string()));
        let window = match resolve_window(
            WindowRequest {
                duration_seconds: None,
                valid_from: body.valid_from,
                valid_until: body.expiry,
                timezone,
                schedule: body.schedule.clone(),
            },
            &WindowLimits {
                max_duration_seconds: max_duration,
                max_schedule_length_seconds: policy.ticket_max_schedule_length_seconds,
                now: OffsetDateTime::now_utc(),
                cap_expiry_only: false,
            },
        ) {
            Ok(window) => window,
            Err(message) => return Ok(CreateTicketResponse::BadRequest(bad_request(message))),
        };
        if let Some(role_id) = body.role_id {
            match warpgate_core::ticket_requests::ensure_role_grant(db, role_id, target.id, None)
                .await
            {
                Ok(()) => {}
                Err(WarpgateError::InvalidRequest(message)) => {
                    return Ok(CreateTicketResponse::BadRequest(bad_request(message)));
                }
                Err(error) => return Err(error),
            }
        }

        let secret = generate_ticket_secret();
        let values = Ticket::ActiveModel {
            id: Set(Uuid::new_v4()),
            secret_hash: Set(hash_secret(secret.expose_secret())),
            user_id: Set(user.id),
            target_id: Set(target.id),
            created: Set(OffsetDateTime::now_utc()),
            expiry: Set(window.valid_until),
            valid_from: Set(window.valid_from),
            schedule: Set(window.schedule),
            role_id: Set(body.role_id),
            uses_left: Set(body.number_of_uses),
            description: Set(body.description.clone().unwrap_or_default()),
            origin: Set(Ticket::TicketOrigin::AdminIssued),
        };

        let ticket = values.insert(db).await.context("Error saving ticket")?;

        AuditEvent::TicketCreated {
            ticket_id: ticket.id,
            user_id: user.id,
            username: user.username.clone(),
            target: target.name.clone(),
            actor_user_id: admin.auth.user_id(),
        }
        .emit();

        Ok(CreateTicketResponse::Created(Json(TicketAndSecret {
            secret: secret.expose_secret().clone(),
            ticket: TicketModel::from_entity(ticket, db).await?,
        })))
    }
}
