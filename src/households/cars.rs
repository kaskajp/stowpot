use super::{
    Actor, Edit, Error, PgPool, Planner, PlannerEvents, Postgres, Role, Transaction, Uuid, Value,
};
use chrono::{Datelike, Months, NaiveDate};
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
    #[serde(skip_serializing_if = "Option::is_none")]
    inspection_date: Option<NaiveDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inspection_months: Option<u8>,
    archived: bool,
    history: Vec<Service>,
}

#[derive(Clone, Copy)]
enum Reminder {
    Service,
    Inspection,
}

impl Reminder {
    fn task(self, service_id: Uuid) -> Uuid {
        match self {
            Self::Service => service_id,
            Self::Inspection => Uuid::new_v5(&service_id, b"inspection"),
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Service => "Service",
            Self::Inspection => "Inspection",
        }
    }

    fn due(self, car: &Car) -> Option<NaiveDate> {
        if car.archived {
            return None;
        }
        match self {
            Self::Service => car.next_date,
            Self::Inspection => {
                let months = car.inspection_months.filter(|m| *m > 0)?;
                car.inspection_date?
                    .checked_sub_months(Months::new(months.into()))
            }
        }
    }

    fn changed(self, car: &Car, old: Option<&Car>) -> bool {
        let due = self.due(car);
        due != old.and_then(|c| self.due(c))
            || (due.is_some() && old.is_some_and(|c| c.name != car.name || c.person != car.person))
    }
}

impl Car {
    fn normalize_inspection(&mut self, old: Option<&Car>) -> Result<(), Error> {
        // Earlier clients omit both fields on service updates. An explicit zero clears the reminder.
        if self.inspection_date.is_none() && self.inspection_months.is_none() {
            self.inspection_date = old.and_then(|c| c.inspection_date);
            self.inspection_months = old.and_then(|c| c.inspection_months);
        }
        let months = self.inspection_months.unwrap_or(0);
        if months > 2 || (months > 0 && self.inspection_date.is_none()) {
            return Err(Error::Invalid("invalid inspection reminder"));
        }
        if let Some(date) = self.inspection_date {
            let first = date.checked_sub_months(Months::new(months.into()));
            if date.year() > 9999 || first.is_none_or(|day| day.year() < 1) {
                return Err(Error::Invalid("invalid inspection date"));
            }
            self.inspection_months = Some(months);
        } else {
            self.inspection_months = None;
        }
        Ok(())
    }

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

    fn update_task(
        &self,
        plan: &mut Value,
        task: Uuid,
        reminder: Reminder,
        old: Option<&Car>,
    ) -> Result<(), Error> {
        let tasks = plan["tasks"]
            .as_array_mut()
            .ok_or(Error::Invalid("missing planner tasks"))?;
        let index = tasks
            .iter()
            .position(|t| t["id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(task));
        let Some(day) = reminder.due(self) else {
            if let Some(i) = index {
                tasks.remove(i);
            }
            return Ok(());
        };
        let mut row = json!({"id":task.to_string().to_uppercase(),"title":format!("{} · {}",reminder.title(), self.name),
            "kind":"reminder","dueDay":{"year":day.year(),"month":day.month(),"day":day.day()}});
        if let Some(person) = self.person {
            let id = person.to_string().to_uppercase();
            row["assigneeID"] = json!(id);
            row["reminder"] = json!({"minute":540,"memberIDs":[id]});
        }
        if let Some(i) = index {
            let existing = &tasks[i];
            for key in ["projectID", "labelIDs", "checklist", "parentID"] {
                if let Some(value) = existing.get(key) {
                    row[key] = value.clone();
                }
            }
            if old.and_then(|c| reminder.due(c)) == Some(day) {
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
    car.normalize_inspection(old)?;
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
    let changes = [Reminder::Service, Reminder::Inspection]
        .into_iter()
        .filter(|r| r.changed(&car, old));
    let mut changes = changes.peekable();
    if changes.peek().is_some() {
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
        let version = planner["schemaVersion"]
            .as_u64()
            .ok_or(Error::Invalid("missing planner version"))?;
        for reminder in changes {
            car.update_task(&mut planner, reminder.task(task), reminder, old)?;
        }
        planner["schemaVersion"] = json!(version.max(3));
        if serde_json::to_vec(&planner)?.len() > 96 * 1024 - 128 {
            return Err(Error::TooLarge);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scheduled() -> Car {
        serde_json::from_value(json!({
            "id": Uuid::now_v7(), "revision": 1, "name": "Blue", "make": "", "model": "",
            "registration": "", "unit": "km", "archived": false, "history": [],
            "inspectionDate": "2030-03-31", "inspectionMonths": 1
        }))
        .unwrap()
    }

    #[test]
    fn omitted_inspection_preserves_schedule_but_explicit_clear_removes_it() {
        let old = scheduled();
        let mut fields = serde_json::to_value(&old).unwrap();
        let map = fields.as_object_mut().unwrap();
        map.remove("inspectionDate");
        map.remove("inspectionMonths");
        let mut legacy: Car = serde_json::from_value(fields.clone()).unwrap();
        legacy.normalize_inspection(Some(&old)).unwrap();
        assert_eq!(legacy.inspection_date, old.inspection_date);
        assert!(!Reminder::Inspection.changed(&legacy, Some(&old)));

        fields["inspectionMonths"] = json!(0);
        let mut cleared: Car = serde_json::from_value(fields).unwrap();
        cleared.normalize_inspection(Some(&old)).unwrap();
        assert!(Reminder::Inspection.changed(&cleared, Some(&old)));
        assert_eq!(cleared.inspection_date, None);
    }

    #[test]
    fn invalid_inspection_reminders_are_rejected() {
        let mut car = scheduled();
        car.inspection_months = Some(3);
        assert!(car.normalize_inspection(None).is_err());
        car.inspection_months = Some(2);
        car.inspection_date = None;
        assert!(car.normalize_inspection(None).is_err());
    }
}
