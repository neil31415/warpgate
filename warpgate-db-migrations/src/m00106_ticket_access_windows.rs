use sea_orm_migration::prelude::*;

use crate::m00001_create_ticket::ticket;
use crate::m00010_parameters::parameters;
use crate::m00044_ticket_requests::ticket_request;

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

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // SQLite accepts one ADD COLUMN per ALTER TABLE.
        add_column(
            manager,
            ticket::Entity,
            ColumnDef::new(Alias::new("valid_from"))
                .timestamp_with_time_zone()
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
        add_column(
            manager,
            ticket::Entity,
            ColumnDef::new(Alias::new("role_id"))
                .uuid()
                .null()
                .to_owned(),
        )
        .await?;

        add_column(
            manager,
            ticket_request::Entity,
            ColumnDef::new(Alias::new("valid_from"))
                .timestamp_with_time_zone()
                .null()
                .to_owned(),
        )
        .await?;
        add_column(
            manager,
            ticket_request::Entity,
            ColumnDef::new(Alias::new("valid_until"))
                .timestamp_with_time_zone()
                .null()
                .to_owned(),
        )
        .await?;
        add_column(
            manager,
            ticket_request::Entity,
            ColumnDef::new(Alias::new("timezone"))
                .string_len(64)
                .null()
                .to_owned(),
        )
        .await?;
        add_column(
            manager,
            ticket_request::Entity,
            ColumnDef::new(Alias::new("schedule"))
                .json()
                .null()
                .to_owned(),
        )
        .await?;
        add_column(
            manager,
            ticket_request::Entity,
            ColumnDef::new(Alias::new("role_id"))
                .uuid()
                .null()
                .to_owned(),
        )
        .await?;

        add_column(
            manager,
            parameters::Entity,
            ColumnDef::new(Alias::new("ticket_activation_grace_period_seconds"))
                .big_integer()
                .not_null()
                .default(86_400)
                .to_owned(),
        )
        .await?;
        add_column(
            manager,
            parameters::Entity,
            ColumnDef::new(Alias::new("ticket_max_schedule_length_seconds"))
                .big_integer()
                .not_null()
                .default(7_776_000)
                .to_owned(),
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for column in ["valid_from", "schedule", "role_id"] {
            manager
                .alter_table(
                    Table::alter()
                        .table(ticket::Entity)
                        .drop_column(Alias::new(column))
                        .to_owned(),
                )
                .await?;
        }
        for column in [
            "valid_from",
            "valid_until",
            "timezone",
            "schedule",
            "role_id",
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(ticket_request::Entity)
                        .drop_column(Alias::new(column))
                        .to_owned(),
                )
                .await?;
        }
        for column in [
            "ticket_activation_grace_period_seconds",
            "ticket_max_schedule_length_seconds",
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(parameters::Entity)
                        .drop_column(Alias::new(column))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
