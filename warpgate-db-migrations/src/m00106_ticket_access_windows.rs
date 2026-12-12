use sea_orm::DbBackend;
use sea_orm_migration::prelude::*;

use crate::m00001_create_ticket::ticket;
use crate::m00010_parameters::parameters;
use crate::m00044_ticket_requests::ticket_request;

/// Absolute and weekly access windows, plus the grace period and schedule cap.
///
/// SQLite accepts one change per `ALTER TABLE`, so each column is its own statement.
#[derive(DeriveMigrationName)]
pub struct Migration;

async fn add_column(
    manager: &SchemaManager<'_>,
    table: impl IntoTableRef,
    mut column: ColumnDef,
) -> Result<(), DbErr> {
    manager
        .alter_table(
            Table::alter()
                .table(table)
                .add_column(&mut column)
                .to_owned(),
        )
        .await
}

async fn drop_column(
    manager: &SchemaManager<'_>,
    table: impl IntoTableRef,
    column: Alias,
) -> Result<(), DbErr> {
    manager
        .alter_table(Table::alter().table(table).drop_column(column).to_owned())
        .await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column(
            manager,
            ticket::Entity,
            ColumnDef::new(Alias::new("valid_from"))
                .timestamp()
                .null()
                .to_owned(),
        )
        .await?;
        add_column(
            manager,
            ticket::Entity,
            ColumnDef::new(Alias::new("schedule"))
                .json()
                .null()
                .to_owned(),
        )
        .await?;

        for column in [
            ColumnDef::new(Alias::new("valid_from"))
                .timestamp()
                .null()
                .to_owned(),
            ColumnDef::new(Alias::new("valid_until"))
                .timestamp()
                .null()
                .to_owned(),
            ColumnDef::new(Alias::new("timezone"))
                .string_len(64)
                .null()
                .to_owned(),
            ColumnDef::new(Alias::new("schedule"))
                .json()
                .null()
                .to_owned(),
        ] {
            add_column(manager, ticket_request::Entity, column).await?;
        }

        add_column(
            manager,
            parameters::Entity,
            ColumnDef::new(Alias::new("ticket_approval_grace_seconds"))
                .big_integer()
                .not_null()
                .default(86_400)
                .to_owned(),
        )
        .await?;
        add_column(
            manager,
            parameters::Entity,
            ColumnDef::new(Alias::new("ticket_max_schedule_span_seconds"))
                .big_integer()
                .null()
                .default(90 * 24 * 60 * 60)
                .to_owned(),
        )
        .await?;

        // MySQL's implicit TIMESTAMP default is NOT NULL, which rejects the
        // nullable window bounds. See m00001.
        if manager.get_database_backend() == DbBackend::MySql {
            let db = manager.get_connection();
            for statement in [
                "ALTER TABLE `tickets` MODIFY COLUMN `valid_from` TIMESTAMP NULL DEFAULT NULL",
                "ALTER TABLE `ticket_requests` MODIFY COLUMN `valid_from` TIMESTAMP NULL DEFAULT NULL",
                "ALTER TABLE `ticket_requests` MODIFY COLUMN `valid_until` TIMESTAMP NULL DEFAULT NULL",
            ] {
                db.execute_unprepared(statement).await?;
            }
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column(
            manager,
            parameters::Entity,
            Alias::new("ticket_max_schedule_span_seconds"),
        )
        .await?;
        drop_column(
            manager,
            parameters::Entity,
            Alias::new("ticket_approval_grace_seconds"),
        )
        .await?;
        for column in ["schedule", "timezone", "valid_until", "valid_from"] {
            drop_column(manager, ticket_request::Entity, Alias::new(column)).await?;
        }
        drop_column(manager, ticket::Entity, Alias::new("schedule")).await?;
        drop_column(manager, ticket::Entity, Alias::new("valid_from")).await
    }
}
