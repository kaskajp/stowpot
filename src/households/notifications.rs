use super::Actor;
use crate::error::Error;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Serialize, FromRow)]
pub(crate) struct Preferences {
    todo: bool,
    reminder: bool,
    homework: bool,
    chore: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Todo,
    Reminder,
    Homework,
    Chore,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    kind: Kind,
    enabled: bool,
}

pub(crate) async fn preferences(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    change: Option<Change>,
) -> Result<Preferences, Error> {
    let (mut tx, _) = actor.access(pool, membership).await?;
    let mut prefs = sqlx::query_as::<_, Preferences>(
        "SELECT todo, reminder, homework, chore FROM household_notifications WHERE membership_id = $1",
    )
    .bind(membership)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or(Preferences {
        todo: true,
        reminder: true,
        homework: true,
        chore: true,
    });
    if let Some(change) = change {
        match change.kind {
            Kind::Todo => prefs.todo = change.enabled,
            Kind::Reminder => prefs.reminder = change.enabled,
            Kind::Homework => prefs.homework = change.enabled,
            Kind::Chore => prefs.chore = change.enabled,
        }
        sqlx::query(
            "INSERT INTO household_notifications (membership_id, todo, reminder, homework, chore)
             VALUES ($1,$2,$3,$4,$5) ON CONFLICT (membership_id) DO UPDATE SET
             todo=EXCLUDED.todo, reminder=EXCLUDED.reminder, homework=EXCLUDED.homework, chore=EXCLUDED.chore",
        )
        .bind(membership)
        .bind(prefs.todo)
        .bind(prefs.reminder)
        .bind(prefs.homework)
        .bind(prefs.chore)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(prefs)
}
