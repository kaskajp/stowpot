use super::{Actor, Error, PgPool, PlannerEvents, Postgres, Role, Transaction, Uuid, Value};
use std::collections::{HashMap, HashSet};

pub(super) async fn person_name(
    tx: &mut Transaction<'_, Postgres>,
    household: Uuid,
    role: Role,
    person: Option<Uuid>,
) -> Result<Option<String>, Error> {
    let Some(id) = person else { return Ok(None) };
    sqlx::query_scalar(
        "SELECT coalesce(person_name,name) FROM household_members
         WHERE household_id=$1 AND role=$2 AND coalesce(person_id,id)=$3 LIMIT 1 FOR SHARE",
    )
    .bind(household)
    .bind(role)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .map(Some)
    .ok_or(Error::Conflict(
        "select an existing person with the same role",
    ))
}

pub(crate) async fn link(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    device: Uuid,
    person: Uuid,
    events: &PlannerEvents,
) -> Result<(), Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    let role = sqlx::query_scalar(
        "SELECT role FROM household_members WHERE id=$1 AND household_id=$2
         AND device_client IS NOT NULL AND person_id IS NULL AND id<>$3
         AND NOT EXISTS (SELECT 1 FROM household_members WHERE household_id=$2 AND person_id=$1)
         FOR UPDATE",
    )
    .bind(device)
    .bind(access.id)
    .bind(person)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Conflict("select an unlinked device"))?;
    let name = person_name(&mut tx, access.id, role, Some(person)).await?;
    sqlx::query("UPDATE household_members SET person_id=$2, person_name=$3 WHERE id=$1")
        .bind(device)
        .bind(person)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE household_cars SET car = car || jsonb_build_object('person',$3::uuid,'revision',(car->>'revision')::bigint+1)
        WHERE household_id=$1 AND car->>'person'=$2")
        .bind(access.id).bind(device.to_string()).bind(person).execute(&mut *tx).await?;
    let planner: Option<Value> = sqlx::query_scalar("SELECT planner FROM households WHERE id=$1")
        .bind(access.id)
        .fetch_one(&mut *tx)
        .await?;
    if let Some(mut data) = planner {
        assign(&mut data, &HashMap::from([(device, person)]));
        sqlx::query("UPDATE households SET planner=$2, revision=revision+1 WHERE id=$1")
            .bind(access.id)
            .bind(data)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let _ = events.0.send(access.id);
    Ok(())
}

pub(super) async fn normalize(
    tx: &mut Transaction<'_, Postgres>,
    household: Uuid,
    planner: &mut Value,
) -> Result<(), Error> {
    let links: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id,person_id FROM household_members WHERE household_id=$1 AND person_id IS NOT NULL",
    )
    .bind(household)
    .fetch_all(&mut **tx)
    .await?;
    if !links.is_empty() {
        assign(planner, &links.into_iter().collect());
    }
    Ok(())
}

fn assign(planner: &mut Value, links: &HashMap<Uuid, Uuid>) {
    let Some(tasks) = planner.get_mut("tasks").and_then(Value::as_array_mut) else {
        return;
    };
    for task in tasks {
        if let Some(id) = task.get_mut("assigneeID") {
            replace(id, links);
        }
        let Some(ids) = task
            .pointer_mut("/reminder/memberIDs")
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        let mut seen = HashSet::new();
        ids.retain_mut(|id| replace(id, links).is_none_or(|person| seen.insert(person)));
    }
}

fn replace(value: &mut Value, links: &HashMap<Uuid, Uuid>) -> Option<Uuid> {
    let id = Uuid::parse_str(value.as_str()?).ok()?;
    let Some(person) = links.get(&id) else {
        return Some(id);
    };
    *value = Value::String(person.to_string().to_uppercase());
    Some(*person)
}
