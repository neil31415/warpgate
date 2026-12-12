use poem_openapi::{Enum, Object};
use sea_orm::entity::prelude::*;
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;
use warpgate_common::{TargetId, UserId, WeeklySchedule};

#[derive(Debug, PartialEq, Eq, Serialize, Clone, Enum, EnumIter, DeriveActiveEnum)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(16))")]
#[oai(rename = "TicketRequestStatus")]
pub enum TicketRequestStatus {
    #[sea_orm(string_value = "pending")]
    Pending,
    #[sea_orm(string_value = "approved")]
    Approved,
    #[sea_orm(string_value = "denied")]
    Denied,
    /// An admin withdrew an approval before the user activated it.
    #[sea_orm(string_value = "revoked")]
    Revoked,
    /// The window ended, or the activation grace period passed, before use.
    #[sea_orm(string_value = "expired")]
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Object)]
#[sea_orm(table_name = "ticket_requests")]
#[oai(rename = "TicketRequest")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: UserId,
    pub target_id: TargetId,
    pub requested_duration_seconds: Option<i64>,
    /// Inclusive start of an absolute window. `None` when the ticket starts at activation.
    pub valid_from: Option<OffsetDateTime>,
    /// Inclusive end of an absolute window, or the overall end of a weekly schedule.
    pub valid_until: Option<OffsetDateTime>,
    /// IANA zone the requester used when choosing the window. Display only;
    /// instants are stored in UTC.
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub timezone: Option<String>,
    #[sea_orm(column_type = "Json", nullable)]
    pub schedule: Option<WeeklySchedule>,
    #[sea_orm(column_type = "Text")]
    pub description: String,
    pub status: TicketRequestStatus,
    pub resolved_by_user_id: Option<UserId>,
    pub ticket_id: Option<Uuid>,
    pub created: OffsetDateTime,
    pub resolved_at: Option<OffsetDateTime>,
    #[sea_orm(column_type = "Text", nullable)]
    pub deny_reason: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::User::Entity",
        from = "Column::UserId",
        to = "super::User::Column::Id"
    )]
    User,
    #[sea_orm(
        belongs_to = "super::Target::Entity",
        from = "Column::TargetId",
        to = "super::Target::Column::Id"
    )]
    Target,
    #[sea_orm(
        belongs_to = "super::Ticket::Entity",
        from = "Column::TicketId",
        to = "super::Ticket::Column::Id"
    )]
    Ticket,
}

impl Related<super::User::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl Related<super::Target::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Target.def()
    }
}

impl Related<super::Ticket::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Ticket.def()
    }
}

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(mut self, _db: &C, _insert: bool) -> Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        self.valid_from = crate::instant::utc_option(self.valid_from);
        self.valid_until = crate::instant::utc_option(self.valid_until);
        self.created = crate::instant::utc_required(self.created);
        self.resolved_at = crate::instant::utc_option(self.resolved_at);
        Ok(self)
    }
}
