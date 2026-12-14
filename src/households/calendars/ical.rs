use crate::error::Error;
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use uuid::Uuid;

const INVALID: Error = Error::Invalid("invalid calendar activity");

#[derive(Deserialize)]
struct Day {
    year: i32,
    month: u32,
    day: u32,
}

impl Day {
    fn date(&self) -> Result<NaiveDate, Error> {
        NaiveDate::from_ymd_opt(self.year, self.month, self.day)
            .filter(|_| (1..=9999).contains(&self.year))
            .ok_or(INVALID)
    }
}

#[derive(Deserialize)]
struct Time {
    zone: Tz,
    start: Option<String>,
    end: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Frequency {
    Daily,
    Weekly,
    Biweekly,
    Monthly,
    Yearly,
}

#[derive(Deserialize)]
struct Recurrence {
    frequency: Frequency,
    until: Option<Day>,
    skipped: Vec<Day>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    id: Uuid,
    title: String,
    first_day: Day,
    last_day: Day,
    time: Option<Time>,
    recurrence: Option<Recurrence>,
}

fn line(out: &mut String, value: &str) {
    let mut width = 0;
    for c in value.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

fn escape(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect::<String>()
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace(';', "\\;")
        .replace(',', "\\,")
}

fn clock(value: &str) -> Result<NaiveTime, Error> {
    NaiveTime::parse_from_str(value, "%H:%M").map_err(|_| INVALID)
}

fn property(name: &str, day: NaiveDate, at: Option<(Tz, NaiveTime)>) -> String {
    match at {
        None => format!("{name};VALUE=DATE:{}", day.format("%Y%m%d")),
        Some((zone, time)) => format!(
            "{name};TZID={zone}:{}",
            day.and_time(time).format("%Y%m%dT%H%M%S")
        ),
    }
}

impl Recurrence {
    fn write(&self, out: &mut String, at: Option<(Tz, NaiveTime)>) -> Result<(), Error> {
        let frequency = match self.frequency {
            Frequency::Daily => "DAILY",
            Frequency::Weekly => "WEEKLY",
            Frequency::Biweekly => "WEEKLY;INTERVAL=2",
            Frequency::Monthly => "MONTHLY",
            Frequency::Yearly => "YEARLY",
        };
        let mut rule = format!("RRULE:FREQ={frequency}");
        if let Some(until) = &self.until {
            let date = until.date()?;
            let limit = match at {
                None => date.format("%Y%m%d").to_string(),
                Some((zone, _)) => zone
                    .from_local_datetime(&date.and_hms_opt(23, 59, 59).ok_or(INVALID)?)
                    .latest()
                    .ok_or(INVALID)?
                    .with_timezone(&Utc)
                    .format("%Y%m%dT%H%M%SZ")
                    .to_string(),
            };
            rule.push_str(&format!(";UNTIL={limit}"));
        }
        line(out, &rule);
        for day in &self.skipped {
            line(out, &property("EXDATE", day.date()?, at));
        }
        Ok(())
    }
}

impl Activity {
    fn write(&self, out: &mut String, stamp: &str, revision: i64) -> Result<(), Error> {
        let first = self.first_day.date()?;
        let last = self.last_day.date()?;
        if first > last || (self.recurrence.is_some() && first != last) {
            return Err(INVALID);
        }
        line(out, "BEGIN:VEVENT");
        line(out, &format!("UID:{}@homepoint", self.id));
        line(out, &format!("DTSTAMP:{stamp}"));
        line(out, &format!("SEQUENCE:{revision}"));
        line(out, &format!("URL:homepoint://activity/{}", self.id));
        let mut title = escape(&self.title);
        let mut at = None;
        if let Some(time) = &self.time {
            let start = time.start.as_deref().map(clock).transpose()?;
            let end = time.end.as_deref().map(clock).transpose()?;
            at = Some((time.zone, start.or(end).ok_or(INVALID)?));
            if start.is_none() {
                title = format!("{title} · End");
                line(out, &property("DTSTART", last, at));
            } else {
                line(out, &property("DTSTART", first, at));
                if let Some(end) = end {
                    line(out, &property("DTEND", last, Some((time.zone, end))));
                }
            }
        } else {
            line(out, &property("DTSTART", first, None));
            line(
                out,
                &property("DTEND", last.succ_opt().ok_or(INVALID)?, None),
            );
        }
        line(out, &format!("SUMMARY:{title}"));
        if let Some(rule) = &self.recurrence {
            rule.write(out, at)?;
        }
        line(out, "END:VEVENT");
        Ok(())
    }
}

pub(super) fn render(value: serde_json::Value, revision: i64) -> Result<String, Error> {
    let activities: Vec<Activity> = serde_json::from_value(value).map_err(|_| INVALID)?;
    let mut out = String::new();
    for field in [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//Stowpot//Homepoint//EN",
        "CALSCALE:GREGORIAN",
        "X-WR-CALNAME:Homepoint",
    ] {
        line(&mut out, field);
    }
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    for activity in activities {
        activity.write(&mut out, &stamp, revision)?;
    }
    line(&mut out, "END:VCALENDAR");
    Ok(out)
}
