use super::{Actor, Error, PgPool, Postgres, Role, Transaction, Uuid, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::types::Json;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    List,
    Offline,
    Save { entry: Entry },
    Remove { id: Uuid, revision: i64 },
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Contact,
    Insurance,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InsuranceLink {
    label: String,
    url: String,
}

impl InsuranceLink {
    fn valid(&self) -> bool {
        let Some(address) = self.url.strip_prefix("https://") else {
            return false;
        };
        let host = address.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty()
            && host.is_ascii()
            && !host.contains(['@', '%'])
            && self.label.len() <= 100
            && self.label.trim() == self.label
            && !self.label.contains(char::is_control)
            && self.url.len() <= 2048
            && !self
                .url
                .contains(['\\', '<', '>', '"', '{', '}', '|', '^', '`'])
            && !self.url.contains(char::is_whitespace)
            && !self.url.contains(char::is_control)
            && reqwest::Url::parse(&self.url).is_ok_and(|url| url.has_host())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    id: Uuid,
    revision: i64,
    kind: Kind,
    name: String,
    purpose: String,
    number: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    reference: String,
    #[serde(default)]
    renewal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    links: Option<Vec<InsuranceLink>>,
    #[serde(default)]
    offline: bool,
    #[serde(default)]
    family: bool,
}

impl Entry {
    fn validate(&self) -> Result<(), Error> {
        let digits = self.number.bytes().filter(u8::is_ascii_digit).count();
        let valid_number = (3..=20).contains(&digits)
            && self.number.len() <= 40
            && self
                .number
                .strip_prefix('+')
                .unwrap_or(&self.number)
                .bytes()
                .all(|c| c.is_ascii_digit() || b" ()-.".contains(&c));
        let links = self.links.as_deref().unwrap_or_default();
        let valid_kind = match self.kind {
            Kind::Contact => {
                links.is_empty()
                    && valid_number
                    && self.reference.is_empty()
                    && self.renewal.is_empty()
            }
            Kind::Insurance => {
                !self.family
                    && !self.offline
                    && (valid_number || self.number.is_empty())
                    && links.len() <= 8
                    && links.iter().all(InsuranceLink::valid)
            }
        };
        if !valid_kind
            || self.name.is_empty()
            || self.purpose.is_empty()
            || [&self.name, &self.purpose, &self.reference, &self.number]
                .iter()
                .any(|s| s.len() > 160 || s.trim() != *s || s.contains(char::is_control))
            || [&self.note, &self.renewal]
                .iter()
                .any(|s| s.len() > 2048 || s.contains('\0'))
        {
            return Err(Error::Invalid("invalid emergency details"));
        }
        Ok(())
    }

    fn basic(&self) -> Value {
        json!({"name": self.name, "purpose": self.purpose, "number": self.number})
    }
}

pub(crate) async fn execute(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    command: Command,
) -> Result<Value, Error> {
    let (tx, access) = actor.access(pool, membership).await?;
    run(tx, access.id, access.role, command).await
}

pub(super) async fn run(
    mut tx: Transaction<'_, Postgres>,
    home: Uuid,
    role: Role,
    command: Command,
) -> Result<Value, Error> {
    if role != Role::Adult && !matches!(command, Command::List | Command::Offline) {
        return Err(Error::Forbidden("adult emergency access required"));
    }
    let offline = matches!(command, Command::Offline);
    match command {
        Command::List | Command::Offline => {}
        Command::Save { mut entry } => {
            entry.validate()?;
            let old: Option<Json<Entry>> = sqlx::query_scalar(
                "SELECT entry FROM household_emergency WHERE household_id=$1 AND id=$2 FOR UPDATE",
            )
            .bind(home)
            .bind(entry.id)
            .fetch_optional(&mut *tx)
            .await?;
            let current = match old {
                Some(Json(previous)) => {
                    if entry.links.is_none() {
                        entry.links = previous.links;
                    }
                    previous.revision == entry.revision && previous.kind == entry.kind
                }
                None => entry.revision == 0,
            };
            if !current {
                return Err(Error::Conflict("emergency entry changed"));
            }
            entry.links = entry.links.filter(|links| !links.is_empty());
            entry.revision += 1;
            sqlx::query(
                "INSERT INTO household_emergency(household_id,id,entry) VALUES ($1,$2,$3)
                ON CONFLICT (household_id,id) DO UPDATE SET entry=excluded.entry",
            )
            .bind(home)
            .bind(entry.id)
            .bind(Json(entry))
            .execute(&mut *tx)
            .await?;
        }
        Command::Remove { id, revision } => {
            let removed = sqlx::query(
                "DELETE FROM household_emergency
                 WHERE household_id=$1 AND id=$2 AND (entry->>'revision')::bigint=$3",
            )
            .bind(home)
            .bind(id)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
            if removed.rows_affected() != 1 {
                return Err(Error::Conflict("emergency entry changed"));
            }
        }
    }
    let entries: Vec<Json<Entry>> = sqlx::query_scalar(
        "SELECT entry FROM household_emergency WHERE household_id=$1 ORDER BY lower(entry->>'name'),id"
    ).bind(home).fetch_all(&mut *tx).await?;
    let result = if offline || role == Role::Child {
        let contacts: Vec<_> = entries
            .iter()
            .filter(|x| {
                x.kind == Kind::Contact
                    && (role == Role::Adult || x.family)
                    && (!offline || x.offline)
            })
            .map(|x| x.basic())
            .collect();
        json!({"items":contacts})
    } else {
        json!({"items":entries})
    };
    if serde_json::to_vec(&result)?.len() > 96 * 1024 {
        return Err(Error::TooLarge);
    }
    tx.commit().await?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_online_insurance_accepts_assistance_links() {
        let mut policy: Entry = serde_json::from_value(json!({
            "id": Uuid::nil(), "revision": 0, "kind": "insurance",
            "name": "Insurer", "purpose": "Car", "number": "2025550142",
            "note": "Have your policy number ready",
            "links": [{"label": "Help", "url": "https://example.org/help?lang=sv#start"}]
        }))
        .unwrap();
        assert!(policy.validate().is_ok());
        policy.offline = true;
        assert!(policy.validate().is_err());
        policy.offline = false;
        policy.kind = Kind::Contact;
        assert!(policy.validate().is_err());
    }

    #[test]
    fn reject_unsafe_insurance_destinations() {
        for url in [
            "http://example.org",
            "javascript:alert(1)",
            "https:///help",
            "https://example.org@other.org",
            "https://user:pass@example.org",
            "https://example.org\n.evil",
            r"https://example.org\@other.org",
            "https://%65xample.org",
        ] {
            assert!(
                !InsuranceLink {
                    label: String::new(),
                    url: url.into()
                }
                .valid(),
                "{url}"
            );
        }
    }
}
