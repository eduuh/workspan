//! WorkIQ gathers the facts; typed replies update the same stores as the interactive commands.
use super::native_job_line;
use crate::{Config, Resolved};
use bn_core::feed::{self, FeedItem};
use bn_core::{attention, daily, meetings, util};
use query::Client;
use serde::Deserialize;
use std::collections::HashSet;

mod query;
#[cfg(test)]
mod tests;

type Outcome = Result<(), String>;

pub(crate) fn job_meetings(cfg: &Config, _ctx: Option<&Resolved>) -> i32 {
    run(cfg, "meetings", "BN_MEETINGS_WORKIQ_TIMEOUT", calendar)
}

pub(crate) fn job_sweep(cfg: &Config, _ctx: Option<&Resolved>) -> i32 {
    run(cfg, "m365-sweep", "BN_M365_WORKIQ_TIMEOUT", sweep)
}

fn run(cfg: &Config, name: &str, timeout: &str, work: fn(&Client) -> Outcome) -> i32 {
    let Some(client) = Client::new(cfg, timeout) else {
        native_job_line(&format!("{name}: workiq not found — skipping"), true);
        return 0;
    };
    if let Err(error) = work(&client) {
        native_job_line(&format!("{name}: {error}"), true);
        return 1;
    }
    0
}

fn retire_attention(sources: &[&str], today: &str) {
    for item in attention::open_items(today) {
        if sources.contains(&item.source.as_str()) {
            let _ = attention::ack(&item.id);
        }
    }
}

fn publish(source: &str, items: Vec<FeedItem>) -> Outcome {
    let count = items.len();
    if count != 0 {
        feed::ingest(source, items).map_err(|e| format!("cannot update {source} feed: {e}"))?;
    }
    native_job_line(&format!("{source}: {count} item(s)"), false);
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    id: String,
    subject: String,
    start: Option<String>,
    join_url: Option<String>,
    importance: Option<String>,
}

impl Event {
    fn start(&self) -> &str {
        self.start.as_deref().unwrap_or_default()
    }

    fn order(&self) -> &str {
        if self.start().is_empty() {
            "99:99"
        } else {
            self.start()
        }
    }

    fn rank(&self) -> u8 {
        match self
            .importance
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "critical" => 2,
            "high" => 1,
            _ => 0,
        }
    }

    fn item(&self) -> FeedItem {
        let time = if self.start().is_empty() {
            "??:??"
        } else {
            self.start()
        };
        FeedItem {
            key: self.id.clone(),
            text: format!("{time}  {}", self.subject),
            url: self.join_url.clone().unwrap_or_default(),
        }
    }
}

fn calendar(client: &Client) -> Outcome {
    let today = util::today();
    let day = util::weekday_index(&today).ok_or("invalid calendar date")?;
    let weekday = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ][day as usize];
    let Some(mut events) =
        client.ask::<Event>("meetings", &[("weekday", weekday), ("date", &today)])?
    else {
        return Ok(());
    };
    if events.is_empty() {
        retire_attention(&["meetings"], &today);
        native_job_line(
            &format!("meetings: no important meetings for {today}"),
            false,
        );
        return Ok(());
    }
    events.sort_by(|a, b| a.order().cmp(b.order()));
    publish("meetings", events.iter().map(Event::item).collect())?;
    let now = util::now_epoch_secs();
    let gap_events = events
        .iter()
        .map(|e| meetings::Meeting {
            start: e.start().to_owned(),
            title: e.subject.clone(),
            url: e.join_url.clone().unwrap_or_default(),
        })
        .collect();
    if meetings::ingest(gap_events, &today, now).is_err() {
        native_job_line("meetings: could not update gap cache", true);
    }
    retire_attention(&["meetings"], &today);
    let time = util::clock_hm(now);
    let next = events
        .iter()
        .filter(|e| e.order() >= time.as_str() && e.rank() != 0)
        .min_by_key(|e| std::cmp::Reverse(e.rank()));
    if let Some(event) = next {
        let args = [
            ("subject", event.subject.as_str()),
            ("start", event.start()),
        ];
        let Some(brief) = client.ask::<Message>("meeting-prep", &args)? else {
            return Ok(());
        };
        if !brief.is_empty() {
            return publish(
                "meeting-prep",
                brief.into_iter().map(Message::item).collect(),
            );
        }
    }
    let _ = feed::clear("meeting-prep");
    Ok(())
}

#[derive(Deserialize)]
struct Message {
    id: String,
    #[serde(alias = "title")]
    text: String,
    link: Option<String>,
}

impl Message {
    fn item(self) -> FeedItem {
        FeedItem {
            key: self.id,
            text: self.text,
            url: self.link.unwrap_or_default(),
        }
    }
}

#[derive(Deserialize)]
struct Owed {
    id: Option<String>,
    who: String,
    topic: String,
    days: Option<i64>,
    link: Option<String>,
}

impl Owed {
    fn item(self) -> FeedItem {
        FeedItem {
            text: format!(
                "{}d  {} — {}",
                self.days.unwrap_or_default(),
                self.who,
                self.topic
            ),
            key: self.id.unwrap_or(self.who),
            url: self.link.unwrap_or_default(),
        }
    }
}

#[derive(Deserialize)]
struct Commitment {
    text: String,
    link: Option<String>,
}

fn commitments(cfg: &Config, today: &str, rows: Vec<Commitment>) {
    if rows.is_empty() {
        return;
    }
    if daily::ensure_today(cfg, today).is_err() {
        native_job_line("m365-sweep: could not read daily goals", true);
        return;
    }
    let mut known: HashSet<_> = daily::view(cfg, today)
        .front
        .goals
        .into_iter()
        .map(|g| g.text)
        .chain(
            daily::scheduled_pending(cfg, today)
                .into_iter()
                .map(|g| g.text),
        )
        .collect();
    let mut added = 0;
    for row in rows {
        let text = row.text.trim();
        if text.is_empty() || known.contains(text) {
            continue;
        }
        let link = daily::resolve_link(None, row.link.as_deref());
        if daily::add(cfg, today, text, link, None).is_ok() {
            known.insert(text.to_owned());
            added += 1;
        }
    }
    native_job_line(
        &format!("m365-sweep: {added} new daily commitment(s)"),
        false,
    );
}

fn sweep(client: &Client) -> Outcome {
    let today = util::today();
    retire_attention(&["email", "teams"], &today);
    for source in ["email", "teams"] {
        if let Some(rows) = client.ask::<Message>(&format!("m365-{source}"), &[])? {
            publish(source, rows.into_iter().map(Message::item).collect())?;
        }
    }
    if let Some(rows) = client.ask("m365-commitments", &[])? {
        commitments(client.cfg, &today, rows);
    }
    if let Some(mut rows) = client.ask::<Owed>("m365-owed", &[])? {
        rows.sort_by_key(|row| std::cmp::Reverse(row.days.unwrap_or_default()));
        publish("owe", rows.into_iter().map(Owed::item).collect())?;
    }
    Ok(())
}
