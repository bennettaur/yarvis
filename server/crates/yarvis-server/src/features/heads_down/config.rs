//! Heads-down settings, stored under the `headsDown` key in
//! `~/.yarvis/settings.json`. Per machine, like the rest of that file, which
//! is the point for working hours: a day-job laptop keeps office hours and a
//! contracting one may tag people at any time.
//! Ported from `sidecar/src/headsDown/config.ts`.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, NaiveTime, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingHours {
    /// Days of the week it applies to, 0 = Sunday.
    pub days: Vec<u32>,
    /// Start and end as local "HH:MM". An end at or before the start runs past midnight.
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NightShift {
    /// Start and end as local "HH:MM". An end at or before the start runs past midnight.
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadsDownConfig {
    /// The shortest and longest the loop sleeps between passes, in minutes.
    pub min_sleep_minutes: i64,
    pub max_sleep_minutes: i64,
    /// The least it sleeps when there is little to do: outside working hours,
    /// when every stream is waiting, or when the user hasn't replied for a while.
    pub idle_sleep_minutes: i64,
    /// When the user works, and so when it is fine to tag someone in a
    /// message. `None` means any time.
    pub working_hours: Option<WorkingHours>,
    /// How long without a reply before the user counts as away, in minutes.
    pub user_away_after_minutes: i64,
    /// How long one pass may run before it is stopped, in minutes. A slow
    /// local model can need well past the default to get through a pass.
    pub pass_timeout_minutes: i64,
    /// The model passes run on. `None` uses the default chat model.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// The user's standing rules for every pass on this machine, in their own
    /// words (ex. "don't merge PRs while the market is open").
    pub guidance: Option<String>,
    /// The most routines one pass takes on. Each costs steps and time a pass
    /// would otherwise spend on the work streams. 0 turns them off.
    pub max_routines_per_pass: i64,
    /// How long a ship stream watches production after its deploy finishes,
    /// and how often it looks in that time, in minutes.
    pub ship_monitor_window_minutes: i64,
    pub ship_check_every_minutes: i64,
    /// Keep a run going without being asked: start one when none is active,
    /// on startup and whenever the loop looks. Stopping the run turns it off.
    pub always_on: bool,
    /// Hours every day when the user is asleep, so passes can be rarer and
    /// routines can opt out.
    pub night_shift: Option<NightShift>,
    /// The least the loop sleeps between passes during night shift, in minutes.
    pub night_shift_min_sleep_minutes: i64,
    /// The most passes the loop starts in one local calendar day, across
    /// runs. `None` for no limit.
    pub max_passes_per_day: Option<i64>,
    /// Routines the user turned on or off, by routine name. A routine with no
    /// entry uses its file's `enabled`. An entry for a routine that no longer
    /// loads is kept, so a file that comes back keeps its switch.
    pub routines: BTreeMap<String, bool>,
}

/// The longest a pass may be allowed to run. A pass holds the loop while it
/// runs, so a stuck one shouldn't be able to block it for more than a few hours.
pub const MAX_PASS_TIMEOUT_MINUTES: i64 = 4 * 60;

/// Bounds on the ship monitoring settings. A check more often than every 5
/// minutes spends a pass on little news; a window past a day is past what a
/// deploy's own alerts are for.
pub const MIN_SHIP_CHECK_MINUTES: i64 = 5;
pub const MAX_SHIP_CHECK_MINUTES: i64 = 240;
pub const MAX_SHIP_MONITOR_WINDOW_MINUTES: i64 = 24 * 60;

/// Past this a pass spends its time on routines rather than the work streams.
pub const MAX_ROUTINES_PER_PASS: i64 = 10;

pub const SETTINGS_KEY: &str = "headsDown";

impl Default for HeadsDownConfig {
    fn default() -> Self {
        Self {
            min_sleep_minutes: 5,
            max_sleep_minutes: 120,
            idle_sleep_minutes: 60,
            working_hours: Some(WorkingHours {
                days: vec![1, 2, 3, 4, 5],
                start: "09:00".into(),
                end: "17:00".into(),
            }),
            user_away_after_minutes: 120,
            pass_timeout_minutes: 20,
            provider: None,
            model: None,
            guidance: None,
            max_routines_per_pass: 2,
            ship_monitor_window_minutes: 60,
            ship_check_every_minutes: 15,
            always_on: false,
            night_shift: None,
            night_shift_min_sleep_minutes: 120,
            max_passes_per_day: None,
            routines: BTreeMap::new(),
        }
    }
}

/// A local "HH:MM", 00:00 to 23:59.
pub fn is_hhmm(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 2 || c.is_ascii_digit())
        && (b[0] < b'2' || (b[0] == b'2' && b[1] <= b'3'))
        && b[3] <= b'5'
}

/// The stored section's integer at `key`, as JS's `Number.isInteger` reads
/// it: a float with no fraction counts.
fn integer(value: Option<&Value>) -> Option<i64> {
    let n = value?.as_number()?;
    n.as_i64().or_else(|| {
        let f = n.as_f64()?;
        (f.fract() == 0.0 && f.abs() < 9e15).then_some(f as i64)
    })
}

/// Reads a stored section the way the sidecar did: defaults for every key
/// left out, and anything a hand edit broke replaced rather than trusted.
pub fn parse_config(stored: Option<&Map<String, Value>>) -> HeadsDownConfig {
    let d = HeadsDownConfig::default();
    let Some(s) = stored else { return d };
    let get = |key: &str| s.get(key);
    // Keys the sidecar spread over the defaults unchecked. A value of the
    // wrong type here would have broken the sidecar too, so the default wins.
    let int_or = |key: &str, fallback: i64| match get(key) {
        None => fallback,
        Some(v) => integer(Some(v)).unwrap_or(fallback),
    };
    let string_or_none = |key: &str, fallback: Option<String>| match get(key) {
        None => fallback,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => None,
    };
    let working_hours = match get("workingHours") {
        None => d.working_hours.clone(),
        Some(v) => serde_json::from_value::<Option<WorkingHours>>(v.clone()).unwrap_or(None),
    };
    let pass_timeout = match get("passTimeoutMinutes").and_then(Value::as_f64) {
        Some(m) if m.is_finite() && m >= 1.0 => (m.min(MAX_PASS_TIMEOUT_MINUTES as f64)) as i64,
        _ => d.pass_timeout_minutes,
    };
    let max_routines = match integer(get("maxRoutinesPerPass")) {
        Some(n) if n >= 0 => n.min(MAX_ROUTINES_PER_PASS),
        _ => d.max_routines_per_pass,
    };
    let bounded = |key: &str, min: i64, max: i64, fallback: i64| match integer(get(key)) {
        Some(n) if n >= min => n.min(max),
        _ => fallback,
    };
    let positive = |key: &str| integer(get(key)).filter(|n| *n >= 1);
    HeadsDownConfig {
        min_sleep_minutes: int_or("minSleepMinutes", d.min_sleep_minutes),
        max_sleep_minutes: int_or("maxSleepMinutes", d.max_sleep_minutes),
        idle_sleep_minutes: int_or("idleSleepMinutes", d.idle_sleep_minutes),
        working_hours,
        user_away_after_minutes: int_or("userAwayAfterMinutes", d.user_away_after_minutes),
        pass_timeout_minutes: pass_timeout,
        provider: string_or_none("provider", None),
        model: string_or_none("model", None),
        guidance: match get("guidance") {
            Some(Value::String(g)) => Some(g.clone()),
            _ => None,
        },
        max_routines_per_pass: max_routines,
        ship_monitor_window_minutes: bounded(
            "shipMonitorWindowMinutes",
            0,
            MAX_SHIP_MONITOR_WINDOW_MINUTES,
            d.ship_monitor_window_minutes,
        ),
        ship_check_every_minutes: bounded(
            "shipCheckEveryMinutes",
            MIN_SHIP_CHECK_MINUTES,
            MAX_SHIP_CHECK_MINUTES,
            d.ship_check_every_minutes,
        ),
        always_on: get("alwaysOn") == Some(&Value::Bool(true)),
        night_shift: valid_night_shift(get("nightShift")),
        night_shift_min_sleep_minutes: positive("nightShiftMinSleepMinutes")
            .unwrap_or(d.night_shift_min_sleep_minutes),
        max_passes_per_day: positive("maxPassesPerDay"),
        routines: valid_routine_switches(get("routines")),
    }
}

/// Keeps only name-to-true/false entries, so a hand-edited map can't break loading.
fn valid_routine_switches(value: Option<&Value>) -> BTreeMap<String, bool> {
    match value {
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| v.as_bool().map(|b| (k.clone(), b)))
            .collect(),
        _ => BTreeMap::new(),
    }
}

fn valid_night_shift(value: Option<&Value>) -> Option<NightShift> {
    let start = value?.get("start")?.as_str()?;
    let end = value?.get("end")?.as_str()?;
    (is_hhmm(start) && is_hhmm(end)).then(|| NightShift {
        start: start.into(),
        end: end.into(),
    })
}

/// The stored settings with defaults filled in. Errors only when the file
/// can't be read or parsed; callers that must keep going fall back to the
/// defaults.
pub async fn get_heads_down_config(
    settings: &SettingsStore,
) -> Result<HeadsDownConfig, SectionError> {
    let stored = settings
        .read_section_async::<Map<String, Value>>(SETTINGS_KEY)
        .await?;
    Ok(parse_config(stored.as_ref()))
}

/// [`get_heads_down_config`], with the defaults when the settings file can't
/// be read: a broken file mustn't stop the loop or take a page down.
pub async fn heads_down_config_or_default(settings: &SettingsStore) -> HeadsDownConfig {
    get_heads_down_config(settings).await.unwrap_or_default()
}

async fn edit_section(
    settings: &SettingsStore,
    edit: impl FnOnce(&mut Map<String, Value>) + Send + 'static,
) -> Result<(), SectionError> {
    settings
        .with_section_async::<Map<String, Value>, (), _>(SETTINGS_KEY, move |stored| {
            let mut next = stored.unwrap_or_default();
            edit(&mut next);
            (SectionUpdate::Save(next), ())
        })
        .await
}

/// Turns always-on off, for when the user stops the run: otherwise the loop
/// would start another.
pub async fn disable_always_on(settings: &SettingsStore) -> Result<(), SectionError> {
    edit_section(settings, |s| {
        s.insert("alwaysOn".into(), Value::Bool(false));
    })
    .await
}

/// Saves the settings form. The routine switches aren't part of it, so they
/// are kept as stored rather than reset by a form that never showed them.
pub async fn save_heads_down_config(
    settings: &SettingsStore,
    input: HeadsDownConfig,
) -> Result<HeadsDownConfig, SectionError> {
    settings
        .with_section_async::<Map<String, Value>, HeadsDownConfig, _>(SETTINGS_KEY, move |stored| {
            let routines = valid_routine_switches(stored.as_ref().and_then(|s| s.get("routines")));
            let next = HeadsDownConfig { routines, ..input };
            let Ok(Value::Object(map)) = serde_json::to_value(&next) else {
                unreachable!("HeadsDownConfig serializes to an object")
            };
            (SectionUpdate::Save(map), next)
        })
        .await
}

/// The user's switch for a routine, or `None` when its file's default decides.
pub fn routine_switch(switches: &BTreeMap<String, bool>, name: &str) -> Option<bool> {
    switches.get(name).copied()
}

/// Forgets the switches for these routines, for a name that starts over: a
/// new routine, or a one-off that finished. Otherwise an old "off" would
/// silently apply to whatever is next saved under the name.
pub async fn clear_routine_switches(
    settings: &SettingsStore,
    names: &[String],
) -> Result<(), SectionError> {
    if names.is_empty() {
        return Ok(());
    }
    let names = names.to_vec();
    edit_section(settings, move |s| {
        let mut routines = valid_routine_switches(s.get("routines"));
        for name in &names {
            routines.remove(name);
        }
        s.insert("routines".into(), serde_json::json!(routines));
    })
    .await
}

/// Turns one routine on or off by name.
pub async fn set_routine_switch(
    settings: &SettingsStore,
    name: &str,
    enabled: bool,
) -> Result<(), SectionError> {
    let name = name.to_string();
    edit_section(settings, move |s| {
        let mut routines = valid_routine_switches(s.get("routines"));
        routines.insert(name, enabled);
        s.insert("routines".into(), serde_json::json!(routines));
    })
    .await
}

fn minutes_of(hhmm: &str) -> u32 {
    let mut parts = hhmm.split(':').map(|p| p.parse::<u32>().unwrap_or(0));
    parts.next().unwrap_or(0) * 60 + parts.next().unwrap_or(0)
}

/// Whether `now` falls in working hours, in `now`'s own time zone (the
/// machine's, outside tests). A shift that runs past midnight belongs to the
/// day it started on.
pub fn is_within_working_hours<Tz: TimeZone>(
    now: &DateTime<Tz>,
    hours: Option<&WorkingHours>,
) -> bool {
    let Some(hours) = hours else { return true };
    let minute = now.hour() * 60 + now.minute();
    let today = now.weekday().num_days_from_sunday();
    let start = minutes_of(&hours.start);
    let end = minutes_of(&hours.end);
    if start < end {
        return hours.days.contains(&today) && minute >= start && minute < end;
    }
    // Overnight: the evening part is on the start day, the morning part on the next.
    let yesterday = (today + 6) % 7;
    (hours.days.contains(&today) && minute >= start)
        || (hours.days.contains(&yesterday) && minute < end)
}

/// Whether `now` falls in night shift: the same window as working hours, every day.
pub fn is_night_shift<Tz: TimeZone>(now: &DateTime<Tz>, night_shift: Option<&NightShift>) -> bool {
    let Some(shift) = night_shift else {
        return false;
    };
    is_within_working_hours(
        now,
        Some(&WorkingHours {
            days: (0..7).collect(),
            start: shift.start.clone(),
            end: shift.end.clone(),
        }),
    )
}

/// When the calendar day of `now`, in its own time zone, started: when the
/// daily pass count resets.
pub fn start_of_local_day<Tz: TimeZone>(now: &DateTime<Tz>) -> DateTime<Utc> {
    let midnight = now.date_naive().and_time(NaiveTime::MIN);
    now.timezone()
        .from_local_datetime(&midnight)
        .earliest()
        // A zone that skips midnight (a DST change at 00:00) starts the day
        // at the first time that exists.
        .or_else(|| {
            now.timezone()
                .from_local_datetime(&(midnight + chrono::Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| now.with_timezone(&Utc), |d| d.with_timezone(&Utc))
}

pub struct SleepInput {
    /// What the pass asked for, in minutes, if anything.
    pub requested_minutes: Option<i64>,
    pub within_working_hours: bool,
    /// Open streams that are awake now.
    pub open_streams: usize,
    /// No open stream can be pushed right now: each waits on the user or someone else.
    pub all_waiting: bool,
    pub user_away: bool,
    pub during_night_shift: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sleep {
    pub minutes: i64,
    pub reason: String,
}

/// How long to sleep after a pass: what the agent asked for, kept within the
/// configured bounds, and at least the idle sleep when there is little it can
/// do. A message from the user still wakes the loop early.
pub fn choose_sleep(input: &SleepInput, config: &HeadsDownConfig) -> Sleep {
    let mut quiet: Vec<&str> = Vec::new();
    if !input.within_working_hours {
        quiet.push("outside working hours");
    }
    if input.open_streams == 0 {
        quiet.push("nothing to push");
    } else if input.all_waiting {
        quiet.push("every stream is waiting");
    }
    if input.user_away {
        quiet.push("no reply from you lately");
    }
    if input.during_night_shift {
        quiet.push("night shift");
    }
    let idle_floor = if quiet.is_empty() {
        config.min_sleep_minutes
    } else {
        config.min_sleep_minutes.max(config.idle_sleep_minutes)
    };
    let floor = if input.during_night_shift {
        idle_floor.max(config.night_shift_min_sleep_minutes)
    } else {
        idle_floor
    };
    let requested = input.requested_minutes.unwrap_or(floor);
    let minutes = config.max_sleep_minutes.min(floor.max(requested));
    let reason = if quiet.is_empty() {
        "work to push".to_string()
    } else {
        quiet.join(", ")
    };
    Sleep { minutes, reason }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use serde_json::json;

    use super::*;

    fn office_hours() -> WorkingHours {
        WorkingHours {
            days: vec![1, 2, 3, 4, 5],
            start: "09:00".into(),
            end: "17:00".into(),
        }
    }

    fn nights() -> WorkingHours {
        WorkingHours {
            days: vec![1, 2, 3, 4, 5],
            start: "20:00".into(),
            end: "02:00".into(),
        }
    }

    /// A local time in a fixed zone, standing in for the sidecar's pinned
    /// test timezone. 2026-10-19 is a Monday.
    fn at(local: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(&format!("{local}-04:00")).unwrap()
    }

    mod is_within_working_hours {
        use super::*;

        #[test]
        fn is_within_office_hours_on_a_weekday_afternoon_and_not_after_five_or_at_the_weekend() {
            let h = office_hours();
            assert!(is_within_working_hours(
                &at("2026-10-19T14:00:00"),
                Some(&h)
            ));
            assert!(!is_within_working_hours(
                &at("2026-10-19T17:00:00"),
                Some(&h)
            ));
            assert!(!is_within_working_hours(
                &at("2026-10-18T14:00:00"),
                Some(&h)
            ));
        }

        #[test]
        fn counts_the_early_hours_of_an_overnight_shift_as_the_day_it_started() {
            let h = nights();
            assert!(is_within_working_hours(
                &at("2026-10-19T23:00:00"),
                Some(&h)
            ));
            assert!(is_within_working_hours(
                &at("2026-10-20T01:30:00"),
                Some(&h)
            ));
            // Saturday 01:30 is still Friday's shift; Monday 01:30 follows a Sunday off.
            assert!(is_within_working_hours(
                &at("2026-10-24T01:30:00"),
                Some(&h)
            ));
            assert!(!is_within_working_hours(
                &at("2026-10-19T01:30:00"),
                Some(&h)
            ));
        }

        #[test]
        fn is_always_within_working_hours_when_none_are_set() {
            assert!(is_within_working_hours(&at("2026-10-18T03:00:00"), None));
        }
    }

    mod choose_sleep {
        use super::*;

        fn busy(requested: Option<i64>) -> SleepInput {
            SleepInput {
                requested_minutes: requested,
                within_working_hours: true,
                open_streams: 2,
                all_waiting: false,
                user_away: false,
                during_night_shift: false,
            }
        }

        #[test]
        fn takes_what_the_pass_asked_for_within_the_configured_bounds() {
            let d = HeadsDownConfig::default();
            assert_eq!(choose_sleep(&busy(Some(10)), &d).minutes, 10);
            assert_eq!(choose_sleep(&busy(Some(1)), &d).minutes, 5);
            assert_eq!(choose_sleep(&busy(Some(600)), &d).minutes, 120);
        }

        #[test]
        fn sleeps_at_least_the_idle_time_when_there_is_little_to_do_and_says_why() {
            let sleep = choose_sleep(
                &SleepInput {
                    requested_minutes: Some(5),
                    within_working_hours: false,
                    open_streams: 2,
                    all_waiting: true,
                    user_away: false,
                    during_night_shift: false,
                },
                &HeadsDownConfig::default(),
            );
            assert_eq!(sleep.minutes, 60);
            assert_eq!(
                sleep.reason,
                "outside working hours, every stream is waiting"
            );
        }

        #[test]
        fn uses_the_shortest_sleep_when_the_pass_asked_for_nothing_and_there_is_work() {
            assert_eq!(
                choose_sleep(&busy(None), &HeadsDownConfig::default()),
                Sleep {
                    minutes: 5,
                    reason: "work to push".into()
                }
            );
        }

        #[test]
        fn says_there_is_nothing_to_push_when_no_stream_is_open() {
            let sleep = choose_sleep(
                &SleepInput {
                    open_streams: 0,
                    all_waiting: true,
                    ..busy(None)
                },
                &HeadsDownConfig::default(),
            );
            assert_eq!(
                sleep,
                Sleep {
                    minutes: 60,
                    reason: "nothing to push".into()
                }
            );
        }

        #[test]
        fn sleeps_at_least_the_night_shift_sleep_and_says_why() {
            let sleep = choose_sleep(
                &SleepInput {
                    during_night_shift: true,
                    ..busy(Some(5))
                },
                &HeadsDownConfig {
                    night_shift_min_sleep_minutes: 90,
                    ..Default::default()
                },
            );
            assert_eq!(
                sleep,
                Sleep {
                    minutes: 90,
                    reason: "night shift".into()
                }
            );
        }
    }

    mod is_night_shift {
        use super::*;

        fn shift() -> NightShift {
            NightShift {
                start: "23:00".into(),
                end: "07:00".into(),
            }
        }

        #[test]
        fn covers_the_hours_every_day_past_midnight_included() {
            let s = shift();
            assert!(is_night_shift(&at("2026-10-18T23:30:00"), Some(&s)));
            assert!(is_night_shift(&at("2026-10-24T03:00:00"), Some(&s)));
            assert!(!is_night_shift(&at("2026-10-19T07:00:00"), Some(&s)));
            assert!(!is_night_shift(&at("2026-10-19T14:00:00"), Some(&s)));
        }

        #[test]
        fn is_never_night_shift_when_none_is_set() {
            assert!(!is_night_shift(&at("2026-10-19T03:00:00"), None));
        }
    }

    #[test]
    fn starts_the_local_day_at_local_midnight() {
        assert_eq!(
            start_of_local_day(&at("2026-10-19T14:00:00")),
            "2026-10-19T04:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
    }

    mod get_heads_down_config {
        use super::*;

        fn stored(section: Value) -> HeadsDownConfig {
            parse_config(section.as_object())
        }

        fn store() -> (tempfile::TempDir, SettingsStore) {
            let dir = tempfile::tempdir().unwrap();
            let store = SettingsStore::new(dir.path().join("settings.json"));
            (dir, store)
        }

        fn write(store: &SettingsStore, section: Value) {
            std::fs::write(store.path(), json!({ "headsDown": section }).to_string()).unwrap();
        }

        #[test]
        fn falls_back_to_the_default_pass_timeout_for_a_nonsensical_stored_value_and_caps_a_huge_one_at_four_hours()
         {
            let timeout =
                |v: Value| stored(json!({ "passTimeoutMinutes": v })).pass_timeout_minutes;
            assert_eq!(timeout(json!(90)), 90);
            for bad in [json!("90"), json!(0), json!(-5), Value::Null] {
                assert_eq!(timeout(bad), 20);
            }
            assert_eq!(timeout(json!(10_000)), 240);
        }

        #[test]
        fn keeps_a_hand_edited_routines_per_pass_within_what_the_page_allows() {
            let routines =
                |v: Value| stored(json!({ "maxRoutinesPerPass": v })).max_routines_per_pass;
            assert_eq!(routines(json!(0)), 0);
            assert_eq!(routines(json!(4)), 4);
            assert_eq!(routines(json!(50)), 10);
            for bad in [json!("3"), json!(-1), json!(1.5), Value::Null] {
                assert_eq!(routines(bad), 2);
            }
        }

        #[test]
        fn drops_hand_edited_routine_switches_it_cant_use() {
            for bad in [
                Value::Null,
                json!("on"),
                json!(["a"]),
                json!(3),
                json!(true),
            ] {
                assert!(stored(json!({ "routines": bad })).routines.is_empty());
            }
            assert_eq!(
                stored(json!({ "routines": { "a": true, "b": "false", "c": 1, "d": null, "e": false } }))
                    .routines,
                BTreeMap::from([("a".to_string(), true), ("e".to_string(), false)])
            );
            assert!(stored(json!({})).routines.is_empty());
        }

        #[tokio::test]
        async fn sets_a_switch_over_a_hand_edited_map_keeping_its_usable_entries_and_the_other_settings()
         {
            let (_dir, store) = store();
            write(
                &store,
                json!({ "routines": { "a": "yes", "b": false }, "maxRoutinesPerPass": 4 }),
            );
            set_routine_switch(&store, "c", true).await.unwrap();
            let config = get_heads_down_config(&store).await.unwrap();
            assert_eq!(
                config.routines,
                BTreeMap::from([("b".to_string(), false), ("c".to_string(), true)])
            );
            assert_eq!(config.max_routines_per_pass, 4);
        }

        #[test]
        fn leaves_always_on_night_shift_and_the_pass_limit_off_unless_they_are_set() {
            let config = stored(json!({}));
            assert!(!config.always_on);
            assert_eq!(config.night_shift, None);
            assert_eq!(config.max_passes_per_day, None);
        }

        #[test]
        fn drops_a_hand_edited_night_shift_or_pass_limit_it_cant_use() {
            assert_eq!(
                stored(json!({ "nightShift": { "start": "25:00", "end": "07:00" } })).night_shift,
                None
            );
            assert_eq!(
                stored(json!({ "nightShift": { "start": "23:00", "end": "07:00" } })).night_shift,
                Some(NightShift {
                    start: "23:00".into(),
                    end: "07:00".into()
                })
            );
            for bad in [json!(0), json!(-3), json!(2.5), json!("50")] {
                assert_eq!(
                    stored(json!({ "maxPassesPerDay": bad })).max_passes_per_day,
                    None
                );
            }
            assert_eq!(
                stored(json!({ "maxPassesPerDay": 40 })).max_passes_per_day,
                Some(40)
            );
        }

        #[tokio::test]
        async fn turns_always_on_off_and_keeps_the_rest() {
            let (_dir, store) = store();
            write(&store, json!({}));
            save_heads_down_config(
                &store,
                HeadsDownConfig {
                    always_on: true,
                    guidance: Some("be nice".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            disable_always_on(&store).await.unwrap();
            let config = get_heads_down_config(&store).await.unwrap();
            assert!(!config.always_on);
            assert_eq!(config.guidance.as_deref(), Some("be nice"));
        }

        #[test]
        fn reads_hhmm() {
            assert!(is_hhmm("00:00") && is_hhmm("23:59") && is_hhmm("19:05"));
            for bad in ["24:00", "9:00", "12:60", "12-00", "ab:cd"] {
                assert!(!is_hhmm(bad), "{bad}");
            }
        }
    }
}
