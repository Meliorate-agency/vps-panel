use super::backups;
use super::backup_offsite;
use crate::db::PanelDb;
use crate::error::{AgentError, AgentResult};
use crate::state::AppState;
use axum::{extract::State, Json};
use chrono::{DateTime, Datelike, Duration, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const SCHEDULE_KEY: &str = "backups.schedule";
const STATE_KEY: &str = "backups.state";
const OVERDUE_KEY: &str = "backup.age";
const TICK: std::time::Duration = std::time::Duration::from_secs(60);
const RETRY_AFTER_MINUTES: i64 = 60;
const RETRIES: u8 = 2;
const KEEP_MIN: u32 = 3;
const KEEP_MAX: u32 = 365;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Every {
    #[serde(rename = "6h")]
    SixHours,
    #[serde(rename = "12h")]
    TwelveHours,
    #[serde(rename = "day")]
    Day,
    #[serde(rename = "week")]
    Week,
}

impl Every {
    fn hours(self) -> i64 {
        match self {
            Every::SixHours => 6,
            Every::TwelveHours => 12,
            Every::Day => 24,
            Every::Week => 7 * 24,
        }
    }

    fn words(self) -> &'static str {
        match self {
            Every::SixHours => "every 6 hours",
            Every::TwelveHours => "every 12 hours",
            Every::Day => "every day",
            Every::Week => "every week",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    pub enabled: bool,
    pub every: Every,
    pub time: String,
    pub weekday: u8,
    pub keep: u32,
    pub since: Option<DateTime<Utc>>,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule { enabled: false, every: Every::Day, time: "03:00".into(), weekday: 6, keep: 0, since: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Ok,
    Partial,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastRun {
    pub task_id: String,
    pub automatic: bool,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub outcome: Option<Outcome>,
    pub message: Option<String>,
    pub total_bytes: Option<u64>,
    pub added_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunState {
    handled_at: Option<DateTime<Utc>>,
    retry_at: Option<DateTime<Utc>>,
    retries: u8,
    last: Option<LastRun>,
    last_complete_at: Option<DateTime<Utc>>,
    repository_bytes: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Finished {
    pub outcome: Option<Outcome>,
    pub message: Option<String>,
    pub complete: bool,
    pub total_bytes: Option<u64>,
    pub added_bytes: Option<u64>,
    pub repository_bytes: Option<u64>,
}

pub fn load<T: DeserializeOwned + Default>(db: &PanelDb, key: &str) -> T {
    db.with(|c| load_from(c, key)).unwrap_or_default()
}

fn load_from<T: DeserializeOwned + Default>(conn: &Connection, key: &str) -> rusqlite::Result<T> {
    let text: Option<String> =
        conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default())
}

pub fn update<T: DeserializeOwned + Default + Serialize>(
    db: &PanelDb,
    key: &str,
    change: impl FnOnce(&mut T),
) -> AgentResult<T> {
    db.with(|conn| {
        let mut value: T = load_from(conn, key)?;
        change(&mut value);
        let text = serde_json::to_string(&value).unwrap_or_default();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, text.as_str()],
        )?;
        Ok(value)
    })
}

pub fn schedule(db: &PanelDb) -> Schedule {
    load(db, SCHEDULE_KEY)
}

fn time_zone(db: &PanelDb) -> Tz {
    db.with(|c| c.query_row("SELECT value FROM settings WHERE key = 'panel.timezone'", [], |r| r.get::<_, String>(0)))
        .ok()
        .and_then(|name| name.trim().parse().ok())
        .unwrap_or(Tz::UTC)
}

fn time_of_day(text: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(text, "%H:%M").ok().filter(|_| text.len() == 5)
}

fn slots(s: &Schedule, now: DateTime<Utc>, tz: Tz) -> Vec<DateTime<Utc>> {
    let at = time_of_day(&s.time).unwrap_or_default();
    let step = s.every.hours().min(24);
    let today = now.with_timezone(&tz).date_naive();
    let mut out: Vec<DateTime<Utc>> = (-8..=8)
        .map(|d| today + Duration::days(d))
        .filter(|day| s.every != Every::Week || day.weekday().num_days_from_monday() == u32::from(s.weekday))
        .flat_map(|day| (0..24 / step).map(move |n| day.and_time(at) + Duration::hours(n * step)))
        .filter_map(|local| {
            tz.from_local_datetime(&local)
                .earliest()
                .or_else(|| tz.from_local_datetime(&(local + Duration::hours(1))).earliest())
        })
        .map(|t| t.with_timezone(&Utc))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn next_run(s: &Schedule, st: &RunState, now: DateTime<Utc>, tz: Tz) -> Option<DateTime<Utc>> {
    if !s.enabled {
        return None;
    }
    if due(s, st, now, tz) {
        return Some(now);
    }
    slots(s, now, tz).into_iter().find(|t| *t > now).into_iter().chain(st.retry_at).min()
}

fn due(s: &Schedule, st: &RunState, now: DateTime<Utc>, tz: Tz) -> bool {
    s.enabled
        && (st.retry_at.is_some_and(|t| t <= now)
            || slots(s, now, tz)
                .into_iter()
                .rfind(|t| *t <= now)
                .is_some_and(|slot| st.handled_at.is_none_or(|handled| slot > handled)))
}

fn overdue(s: &Schedule, st: &RunState, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let since = s.enabled.then_some(s.since.max(st.last_complete_at)).flatten()?;
    let every = Duration::hours(s.every.hours());
    let grace = (every / 4).clamp(Duration::hours(2), Duration::hours(24));
    (now - since > every + grace).then_some(since)
}

impl RunState {
    fn begin(&mut self, task_id: &str, automatic: bool, now: DateTime<Utc>) {
        if automatic {
            if self.retry_at.take().is_none() {
                self.retries = 0;
            }
            self.handled_at = Some(now);
        }
        self.last = Some(LastRun {
            task_id: task_id.into(),
            automatic,
            started_at: now,
            finished_at: None,
            outcome: None,
            message: None,
            total_bytes: None,
            added_bytes: None,
        });
    }

    fn end(&mut self, done: &Finished, now: DateTime<Utc>) {
        let outcome = done.outcome.unwrap_or(Outcome::Failed);
        let Some(last) = self.last.as_mut() else { return };
        last.finished_at = Some(now);
        last.outcome = Some(outcome);
        last.message = done.message.clone();
        last.total_bytes = done.total_bytes;
        last.added_bytes = done.added_bytes;
        let started = last.started_at;
        if last.automatic && outcome == Outcome::Failed && self.retries < RETRIES {
            self.retries += 1;
            self.retry_at = Some(now + Duration::minutes(RETRY_AFTER_MINUTES));
        }
        if done.complete {
            self.last_complete_at = Some(started);
            self.retry_at = None;
        }
        if done.repository_bytes.is_some() {
            self.repository_bytes = done.repository_bytes;
        }
    }

    fn cut_short(&self) -> bool {
        self.last.as_ref().is_some_and(|l| l.finished_at.is_none())
    }
}

pub fn began(db: &PanelDb, task_id: &str, automatic: bool) {
    if let Err(e) = update(db, STATE_KEY, |st: &mut RunState| st.begin(task_id, automatic, Utc::now())) {
        tracing::warn!(error = %e, "could not save the backup state");
    }
}

pub fn ended(db: &PanelDb, done: &Finished) {
    if let Err(e) = update(db, STATE_KEY, |st: &mut RunState| st.end(done, Utc::now())) {
        tracing::warn!(error = %e, "could not save the backup state");
    }
    if done.outcome == Some(Outcome::Ok) {
        crate::notify::task_succeeded(db, backups::AUTO_KIND);
    }
    if done.complete {
        crate::notify::resolved(db, OVERDUE_KEY);
    }
}

const BLOCKS: &[&str] = &["backups.", "snapshots.", "transfers.", "apps.", "db:", "system:", "quick-install"];

async fn server_is_busy(state: &AppState) -> bool {
    state.tasks.live_kinds().iter().any(|kind| kind != super::tailscale::LOGIN_KIND)
        || super::system::self_update_unit_active().await
}

pub async fn schedule_loop(state: AppState) {
    let started = Utc::now();
    loop {
        tokio::time::sleep(TICK).await;
        tick(&state, started).await;
    }
}

async fn tick(state: &AppState, agent_started: DateTime<Utc>) {
    let db = &state.panel_db;
    settle(db, state.tasks.any_live_with_prefix("backups.run"));
    let s = schedule(db);
    if !s.enabled {
        crate::notify::resolved(db, OVERDUE_KEY);
        return;
    }
    let now = Utc::now();
    let st: RunState = load(db, STATE_KEY);
    if due(&s, &st, now, time_zone(db)) && !server_is_busy(state).await {
        if let Err(e) = backups::start(state, None, true, BLOCKS) {
            tracing::info!(error = %e, "the automatic backup waits");
        }
    }
    report_overdue(db, &s, &st, now, agent_started);
}

fn settle(db: &PanelDb, running: bool) {
    let now = Utc::now();
    let st: RunState = load(db, STATE_KEY);
    if st.cut_short() && !running {
        ended(
            db,
            &Finished {
                outcome: Some(Outcome::Failed),
                message: Some("The backup was cut short by a restart.".into()),
                ..Default::default()
            },
        );
    }
    if st.handled_at.is_some_and(|t| t > now) {
        let _ = update(db, STATE_KEY, |st: &mut RunState| st.handled_at = Some(now));
    }
}

fn report_overdue(db: &PanelDb, s: &Schedule, st: &RunState, now: DateTime<Utc>, agent_started: DateTime<Utc>) {
    match overdue(s, st, now) {
        Some(since) if now - agent_started > Duration::hours(2) => {
            crate::notify::backup_overdue(db, OVERDUE_KEY, s.every.words(), since)
        }
        Some(_) => {}
        None => crate::notify::resolved(db, OVERDUE_KEY),
    }
}

#[derive(Serialize)]
pub struct Status {
    enabled: bool,
    every: Every,
    time: String,
    weekday: u8,
    keep: u32,
    time_zone: String,
    next_at: Option<DateTime<Utc>>,
    last: Option<LastRun>,
    last_complete_at: Option<DateTime<Utc>>,
    repository_bytes: Option<u64>,
    offsite: backup_offsite::View,
}

async fn view(state: &AppState) -> Status {
    let db = &state.panel_db;
    let (s, st, tz) = (schedule(db), load::<RunState>(db, STATE_KEY), time_zone(db));
    Status {
        next_at: next_run(&s, &st, Utc::now(), tz),
        enabled: s.enabled,
        every: s.every,
        time: s.time,
        weekday: s.weekday,
        keep: s.keep,
        time_zone: tz.name().to_string(),
        last: st.last,
        last_complete_at: st.last_complete_at,
        repository_bytes: st.repository_bytes,
        offsite: backup_offsite::view(&state.config, db).await,
    }
}

pub async fn status(State(state): State<AppState>) -> Json<Status> {
    Json(view(&state).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    enabled: Option<bool>,
    every: Option<Every>,
    time: Option<String>,
    weekday: Option<u8>,
    keep: Option<u32>,
}

fn changed(old: &Schedule, c: Change, now: DateTime<Utc>) -> AgentResult<Schedule> {
    let mut s = Schedule {
        enabled: c.enabled.unwrap_or(old.enabled),
        every: c.every.unwrap_or(old.every),
        time: c.time.unwrap_or_else(|| old.time.clone()),
        weekday: c.weekday.unwrap_or(old.weekday),
        keep: c.keep.unwrap_or(old.keep),
        since: old.since,
    };
    if time_of_day(&s.time).is_none() {
        return Err(AgentError::Invalid("enter the time as hours and minutes, like 03:00".into()));
    }
    if s.weekday > 6 {
        return Err(AgentError::Invalid("choose a day of the week".into()));
    }
    if s.keep != 0 && !(KEEP_MIN..=KEEP_MAX).contains(&s.keep) {
        return Err(AgentError::Invalid(format!("keep between {KEEP_MIN} and {KEEP_MAX} backups")));
    }
    let same_times = |a: &Schedule, b: &Schedule| {
        (a.enabled, a.every, &a.time) == (b.enabled, b.every, &b.time)
            && (a.weekday == b.weekday || a.every != Every::Week)
    };
    if !same_times(old, &s) {
        s.since = Some(now);
    }
    Ok(s)
}

pub async fn save(State(state): State<AppState>, Json(change): Json<Change>) -> AgentResult<Json<Status>> {
    let db = &state.panel_db;
    let now = Utc::now();
    let old = schedule(db);
    let new = changed(&old, change, now)?;
    if new.since != old.since {
        update(db, STATE_KEY, |st: &mut RunState| {
            st.handled_at = Some(now);
            st.retry_at = None;
            st.retries = 0;
        })?;
        crate::notify::resolved(db, OVERDUE_KEY);
    }
    update(db, SCHEDULE_KEY, |s: &mut Schedule| *s = new)?;
    Ok(Json(view(&state).await))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    fn on(every: Every, time: &str) -> Schedule {
        Schedule { enabled: true, every, time: time.into(), ..Default::default() }
    }

    fn handled(text: &str) -> RunState {
        RunState { handled_at: Some(at(text)), ..Default::default() }
    }

    fn db() -> (tempfile::TempDir, PanelDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = PanelDb::open(&dir.path().join("panel.db")).unwrap();
        db.with(|c| c.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);")).unwrap();
        crate::notify::ensure_schema(&db).unwrap();
        (dir, db)
    }

    #[test]
    fn automatic_backups_are_off_until_someone_turns_them_on() {
        let (_dir, db) = db();
        let s = schedule(&db);
        assert!(!s.enabled);
        assert!(!due(&s, &RunState::default(), Utc::now(), Tz::UTC));
        assert_eq!(next_run(&s, &RunState::default(), Utc::now(), Tz::UTC), None);
        assert_eq!(overdue(&s, &RunState::default(), Utc::now()), None);
    }

    #[test]
    fn the_next_run_follows_the_chosen_interval_and_the_time_zone() {
        let zagreb: Tz = "Europe/Zagreb".parse().unwrap();
        let now = at("2026-01-07T10:00:00Z");
        let next = |s: Schedule| next_run(&s, &RunState { handled_at: Some(now), ..Default::default() }, now, zagreb).unwrap();
        assert_eq!(next(on(Every::Day, "03:00")), at("2026-01-08T02:00:00Z"));
        assert_eq!(next(on(Every::Day, "11:30")), at("2026-01-07T10:30:00Z"));
        assert_eq!(next(on(Every::TwelveHours, "03:00")), at("2026-01-07T14:00:00Z"));
        assert_eq!(next(on(Every::SixHours, "22:00")), at("2026-01-07T15:00:00Z"));
        let sunday = Schedule { weekday: 6, ..on(Every::Week, "03:00") };
        assert_eq!(next(sunday), at("2026-01-11T02:00:00Z"));
        let today_but_past = Schedule { weekday: 2, ..on(Every::Week, "03:00") };
        assert_eq!(next(today_but_past), at("2026-01-14T02:00:00Z"));
    }

    #[test]
    fn a_time_the_clock_change_skips_or_repeats_runs_once() {
        let zagreb: Tz = "Europe/Zagreb".parse().unwrap();
        let s = on(Every::Day, "02:30");
        let spring: Vec<_> = slots(&s, at("2026-03-29T12:00:00Z"), zagreb)
            .into_iter()
            .filter(|t| *t > at("2026-03-28T12:00:00Z") && *t < at("2026-03-29T12:00:00Z"))
            .collect();
        assert_eq!(spring, [at("2026-03-29T01:30:00Z")]);
        let autumn: Vec<_> = slots(&s, at("2026-10-25T12:00:00Z"), zagreb)
            .into_iter()
            .filter(|t| *t > at("2026-10-24T12:00:00Z") && *t < at("2026-10-25T12:00:00Z"))
            .collect();
        assert_eq!(autumn, [at("2026-10-25T00:30:00Z")]);
    }

    #[test]
    fn a_server_that_was_down_for_days_catches_up_with_one_backup() {
        let s = on(Every::SixHours, "03:00");
        let mut st = handled("2026-01-01T03:00:10Z");
        let back = at("2026-01-05T10:00:00Z");
        assert!(due(&s, &st, back, Tz::UTC));
        assert_eq!(next_run(&s, &st, back, Tz::UTC), Some(back));
        st.begin("t", true, back);
        assert!(!due(&s, &st, back + Duration::minutes(1), Tz::UTC));
        assert!(due(&s, &st, at("2026-01-05T15:00:30Z"), Tz::UTC));
    }

    #[test]
    fn a_failed_automatic_backup_is_tried_twice_more_and_then_waits_for_its_time() {
        let s = on(Every::Week, "03:00");
        let failed = Finished { outcome: Some(Outcome::Failed), ..Default::default() };
        let mut now = at("2026-01-11T03:00:20Z");
        let mut st = handled("2026-01-08T00:00:00Z");
        for _ in 0..2 {
            assert!(due(&s, &st, now, Tz::UTC));
            st.begin("t", true, now);
            st.end(&failed, now);
            assert!(!due(&s, &st, now + Duration::minutes(59), Tz::UTC));
            now += Duration::minutes(60);
        }
        assert!(due(&s, &st, now, Tz::UTC));
        st.begin("t", true, now);
        st.end(&failed, now);
        assert!(!due(&s, &st, now + Duration::days(5), Tz::UTC));
        assert!(due(&s, &st, at("2026-01-18T03:00:20Z"), Tz::UTC));
        st.begin("t", true, at("2026-01-18T03:00:20Z"));
        st.end(&failed, at("2026-01-18T03:00:30Z"));
        assert!(st.retry_at.is_some());
    }

    #[test]
    fn a_complete_backup_by_hand_ends_the_retries_and_a_failed_one_starts_none() {
        let now = at("2026-01-11T03:00:20Z");
        let mut st = RunState::default();
        st.begin("t", true, now);
        st.end(&Finished { outcome: Some(Outcome::Failed), ..Default::default() }, now);
        assert!(st.retry_at.is_some());
        st.begin("u", false, now);
        assert!(st.retry_at.is_some());
        st.end(&Finished { outcome: Some(Outcome::Ok), complete: true, ..Default::default() }, now);
        assert_eq!((st.retry_at, st.last_complete_at), (None, Some(now)));
        st.begin("v", false, now);
        st.end(&Finished { outcome: Some(Outcome::Failed), ..Default::default() }, now);
        assert_eq!(st.retry_at, None);
    }

    #[test]
    fn late_backups_are_only_reported_when_automatic_ones_are_on() {
        let s = Schedule { since: Some(at("2026-01-01T00:00:00Z")), ..on(Every::Day, "03:00") };
        let done = |t: &str| RunState { last_complete_at: Some(at(t)), ..Default::default() };
        let now = at("2026-01-10T09:01:00Z");
        assert_eq!(overdue(&s, &done("2026-01-09T03:00:00Z"), now), Some(at("2026-01-09T03:00:00Z")));
        assert_eq!(overdue(&s, &done("2026-01-09T03:02:00Z"), now), None);
        assert_eq!(overdue(&s, &RunState::default(), now), s.since);
        assert_eq!(overdue(&Schedule { enabled: false, ..s.clone() }, &RunState::default(), now), None);
        let six = Schedule { every: Every::SixHours, ..s.clone() };
        assert!(overdue(&six, &done("2026-01-10T01:00:00Z"), now).is_some());
        assert!(overdue(&six, &done("2026-01-10T01:02:00Z"), now).is_none());
        let week = Schedule { every: Every::Week, ..s };
        assert!(overdue(&week, &done("2026-01-02T09:02:00Z"), now).is_none());
        assert!(overdue(&week, &done("2026-01-01T09:00:00Z"), now).is_some());
    }

    #[test]
    fn a_late_backup_is_reported_once_until_there_is_a_new_one() {
        let (_dir, db) = db();
        let marked = || -> i64 { db.with(|c| c.query_row("SELECT count(*) FROM notify_state", [], |r| r.get(0))).unwrap() };
        let now = Utc::now();
        let s = Schedule { since: Some(now - Duration::days(9)), ..on(Every::Day, "03:00") };
        let long_ago = now - Duration::days(1);
        report_overdue(&db, &s, &RunState::default(), now, now);
        assert_eq!(marked(), 0, "a server that has just started gets the time to catch up");
        report_overdue(&db, &s, &RunState::default(), now, long_ago);
        report_overdue(&db, &s, &RunState::default(), now, long_ago);
        assert_eq!(marked(), 1);
        report_overdue(&db, &s, &RunState { last_complete_at: Some(now), ..Default::default() }, now, long_ago);
        assert_eq!(marked(), 0);
    }

    #[test]
    fn a_backup_cut_short_by_a_restart_is_a_failed_one_that_is_tried_again() {
        let (_dir, db) = db();
        began(&db, "t", true);
        settle(&db, true);
        assert!(load::<RunState>(&db, STATE_KEY).cut_short());
        settle(&db, false);
        let st: RunState = load(&db, STATE_KEY);
        assert!(!st.cut_short() && st.retry_at.is_some());
        assert_eq!(st.last.unwrap().outcome, Some(Outcome::Failed));
    }

    #[test]
    fn a_clock_that_went_back_does_not_stop_the_backups() {
        let (_dir, db) = db();
        update(&db, STATE_KEY, |st: &mut RunState| st.handled_at = Some(Utc::now() + Duration::days(400))).unwrap();
        settle(&db, false);
        assert!(load::<RunState>(&db, STATE_KEY).handled_at.unwrap() <= Utc::now());
    }

    #[test]
    fn a_schedule_is_checked_and_starts_counting_when_its_times_change() {
        let now = Utc::now();
        let change = |text: &str| serde_json::from_str::<Change>(text).unwrap();
        let off = Schedule::default();
        for bad in [r#"{"time":"3:00"}"#, r#"{"time":"25:00"}"#, r#"{"weekday":7}"#, r#"{"keep":2}"#, r#"{"keep":400}"#] {
            assert!(changed(&off, change(bad), now).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<Change>(r#"{"every":"hour"}"#).is_err());
        assert!(serde_json::from_str::<Change>(r#"{"offsite":true}"#).is_err());
        let s = changed(&off, change(r#"{"enabled":true,"every":"6h"}"#), now).unwrap();
        assert_eq!((s.enabled, s.every, s.since), (true, Every::SixHours, Some(now)));
        let later = now + Duration::days(1);
        assert_eq!(changed(&s, change(r#"{"keep":10,"weekday":1}"#), later).unwrap().since, Some(now));
        assert_eq!(changed(&s, change(r#"{"time":"04:00"}"#), later).unwrap().since, Some(later));
    }

    #[test]
    fn unreadable_settings_leave_automatic_backups_off() {
        let (_dir, db) = db();
        db.with(|c| c.execute("INSERT INTO settings VALUES ('backups.schedule', 'not json')", [])).unwrap();
        assert_eq!(schedule(&db), Schedule::default());
        assert_eq!(time_zone(&db), Tz::UTC);
        db.with(|c| c.execute("INSERT INTO settings VALUES ('panel.timezone', 'Europe/Zagreb')", [])).unwrap();
        assert_eq!(time_zone(&db).name(), "Europe/Zagreb");
    }
}
