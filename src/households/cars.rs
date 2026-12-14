use super::{
    Actor, Edit, Error, PgPool, Planner, PlannerEvents, Postgres, Role, Transaction, Uuid, Value,
};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::types::Json;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    List { after: Option<Uuid> },
    Save { car: Car },
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Service {
    date: NaiveDate,
    mileage: u32,
    notes: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Car {
    id: Uuid,
    revision: i64,
    name: String,
    make: String,
    model: String,
    year: Option<u16>,
    registration: String,
    unit: String,
    odometer: Option<u32>,
    person: Option<Uuid>,
    next_date: Option<NaiveDate>,
    next_mileage: Option<u32>,
    archived: bool,
    history: Vec<Service>,
}

impl Car {
    fn validate(&self, old: Option<&Car>) -> Result<(), Error> {
        if self.revision != old.map_or(0, |car| car.revision) {
            return Err(Error::Conflict("car changed"));
        }
        let prior = old.map_or(&[][..], |car| car.history.as_slice());
        if !self.history.starts_with(prior)
            || self.history.len() > prior.len() + 1
            || old.is_some_and(|car| !car.history.is_empty() && car.unit != self.unit)
        {
            return Err(Error::Invalid("preserve service history and units"));
        }
        if self.name.trim().is_empty()
            || [&self.name, &self.make, &self.model, &self.registration]
                .iter()
                .any(|s| s.len() > 200 || s.contains(char::is_control))
            || self.year.is_some_and(|n| !(1886..=9999).contains(&n))
            || !matches!(self.unit.as_str(), "km" | "mi")
            || self.odometer.is_some_and(|n| n > 99_999_999)
            || self
                .next_mileage
                .is_some_and(|n| !(1..=99_999_999).contains(&n))
            || self
                .next_date
                .is_some_and(|day| !(1..=9999).contains(&day.year()))
            || self.history.iter().any(|s| {
                !(1..=9999).contains(&s.date.year())
                    || s.notes.len() > 4096
                    || s.notes.contains('\0')
                    || self.odometer.is_none_or(|n| n < s.mileage)
            })
        {
            return Err(Error::Invalid("invalid car or service details"));
        }
        Ok(())
    }

    fn due(&self) -> Option<NaiveDate> {
        self.next_date.filter(|_| !self.archived)
    }

    fn reminder_changed(&self, old: Option<&Car>) -> bool {
        if self.due() != old.and_then(Car::due) {
            return true;
        }
        self.due().is_some() && old.is_some_and(|c| c.name != self.name || c.person != self.person)
    }

    fn update_task(&self, plan: &mut Value, task: Uuid, old: Option<&Car>) -> Result<(), Error> {
        let version = plan["schemaVersion"]
            .as_u64()
            .ok_or(Error::Invalid("missing planner version"))?;
        let tasks = plan["tasks"]
            .as_array_mut()
            .ok_or(Error::Invalid("missing planner tasks"))?;
        let index = tasks
            .iter()
            .position(|t| t["id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(task));
        let Some(day) = self.due() else {
            if let Some(i) = index {
                tasks.remove(i);
            }
            return Ok(());
        };
        let mut row = json!({"id":task.to_string().to_uppercase(),"title":format!("Service · {}",self.name),
            "kind":"reminder","dueDay":{"year":day.year(),"month":day.month(),"day":day.day()}});
        if let Some(person) = self.person {
            let id = person.to_string().to_uppercase();
            row["assigneeID"] = json!(id);
            row["reminder"] = json!({"minute":540,"memberIDs":[id]});
        }
        if let Some(i) = index {
            let existing = &tasks[i];
            for key in ["projectID", "labelIDs", "checklist"] {
                if let Some(value) = existing.get(key) {
                    row[key] = value.clone();
                }
            }
            if old.and_then(Car::due) == Some(day) {
                if let Some(done) = existing.get("completedAt") {
                    row["completedAt"] = done.clone();
                }
            }
            if let Some(minute) = existing.pointer("/reminder/minute") {
                row["reminder"]["minute"] = minute.clone();
            }
            tasks[i] = row;
        } else {
            tasks.push(row);
        }
        plan["schemaVersion"] = json!(version.max(3));
        if serde_json::to_vec(plan)?.len() > 96 * 1024 - 128 {
            return Err(Error::TooLarge);
        }
        Ok(())
    }
}

pub(crate) async fn execute(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    command: Command,
    events: &PlannerEvents,
) -> Result<Value, Error> {
    let (tx, access) = actor.adult(pool, membership).await?;
    run(tx, access.id, command, events).await
}

pub(super) async fn run(
    mut tx: Transaction<'_, Postgres>,
    home: Uuid,
    command: Command,
    events: &PlannerEvents,
) -> Result<Value, Error> {
    let mut car = match command {
        Command::List { after } => {
            let rows: Vec<Value> = sqlx::query_scalar(
                "SELECT car FROM household_cars
                 WHERE household_id=$1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 21",
            )
            .bind(home)
            .bind(after)
            .fetch_all(&mut *tx)
            .await?;
            let mut size = 0;
            let mut items: Vec<Value> = Vec::new();
            for row in rows {
                size += serde_json::to_vec(&row)?.len();
                if size > 110 * 1024 || items.len() == 20 {
                    let last = items.last().ok_or(Error::TooLarge)?;
                    return Ok(json!({"items":items,"next":last["id"]}));
                }
                items.push(row);
            }
            return Ok(json!({"items":items}));
        }
        Command::Save { car } => car,
    };
    let previous: Option<(Json<Car>, Uuid)> = sqlx::query_as(
        "SELECT car, task_id FROM household_cars WHERE household_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(home)
    .bind(car.id)
    .fetch_optional(&mut *tx)
    .await?;
    let old = previous.as_ref().map(|(record, _)| &record.0);
    car.name = car.name.trim().to_owned();
    car.validate(old)?;
    super::people::person_name(&mut tx, home, Role::Adult, car.person).await?;
    car.revision += 1;
    let value = serde_json::to_value(&car)?;
    if serde_json::to_vec(&value)?.len() > 80 * 1024 {
        return Err(Error::TooLarge);
    }
    let task = previous.as_ref().map_or_else(Uuid::now_v7, |(_, id)| *id);
    sqlx::query(
        "INSERT INTO household_cars (household_id,id,task_id,car) VALUES ($1,$2,$3,$4)
                 ON CONFLICT (household_id,id) DO UPDATE SET car=excluded.car",
    )
    .bind(home)
    .bind(car.id)
    .bind(task)
    .bind(&value)
    .execute(&mut *tx)
    .await?;
    if car.reminder_changed(old) {
        let plan: Planner =
            sqlx::query_as("SELECT revision, planner FROM households WHERE id=$1 FOR UPDATE")
                .bind(home)
                .fetch_one(&mut *tx)
                .await?;
        let mut planner = plan.planner.unwrap_or_else(|| {
            json!({
                "schemaVersion": 3, "tasks": [], "activities": [], "shoppingLists": [],
                "categoryMemory": {}, "shoppingAdditions": []
            })
        });
        car.update_task(&mut planner, task, old)?;
        super::save_planner(
            tx,
            home,
            Edit {
                expected_revision: plan.revision,
                planner,
            },
            events,
        )
        .await?;
    } else {
        tx.commit().await?;
    }
    Ok(value)
}
