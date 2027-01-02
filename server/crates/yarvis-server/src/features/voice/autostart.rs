//! Starts the local speech server with Yarvis and when voice is turned on, and
//! restarts it after a crash. Off unless the user turned it on.
//!
//! One supervisor task does all of it, on the instance that runs the
//! background workers, since every instance shares the setting and the port.
//! It only looks after a server this instance started or adopted. One started
//! elsewhere is used as it is, and isn't replaced when it stops.

use std::time::Duration;

use super::config::get_voice_config;
use super::processes::processes;
use super::profiles::get_voice_profile;
use super::server::{
    DownloadState, LOCAL_SPEECH_MODELS, LocalSpeechServer, assert_hub_model_id,
    get_speech_server_settings, read_records,
};
use crate::AppState;
use crate::features::custom_providers::list_custom_providers;
use crate::settings::SectionError;
use yarvis_llm::registry::CUSTOM_PROVIDER_PREFIX;

/// Restarts in a row before giving up.
const MAX_RESTARTS: u32 = 5;

/// How long the supervisor waits between things. Tests shorten it.
#[derive(Debug, Clone, Copy)]
pub struct RestartTiming {
    /// Before the first restart; each one after it waits twice as long.
    pub first_delay: Duration,
    /// A server that ran this long before it crashed starts a new count.
    pub stable_after: Duration,
    /// How often an adopted server is checked, since its exit isn't reported
    /// to a process that didn't spawn it.
    pub adopted_check: Duration,
}

impl Default for RestartTiming {
    fn default() -> Self {
        Self {
            first_delay: Duration::from_secs(5),
            stable_after: Duration::from_secs(10 * 60),
            adopted_check: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Crash {
    /// Tells this crash from a later one: the child's id, or a fresh one for an
    /// adopted server.
    pub id: u64,
    pub error: String,
    pub uptime: Duration,
}

/// Counts the times Start, Stop or turning the setting off overruled whatever
/// the supervisor was doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Generation(u64);

/// What the supervisor and the Start and Stop buttons tell each other.
#[derive(Default)]
pub(super) struct AutoStart {
    /// A supervisor runs in this process.
    supervised: bool,
    /// Kept in memory only, so restarting Yarvis clears it.
    pub stopped_by_user: bool,
    start_wanted: bool,
    /// The supervisor is working out whether to start the server.
    deciding: bool,
    /// A crash waiting for its restart.
    crash: Option<Crash>,
    restarts: u32,
    missing_models_notice: Option<String>,
    /// A server this instance adopted, checked for having died.
    watched: Option<u32>,
    generation: Generation,
}

impl AutoStart {
    /// A start is on its way, so clients offer Stop and keep polling.
    pub fn is_starting(&self) -> bool {
        self.start_wanted || self.deciding || self.crash.is_some()
    }

    pub fn notice(&self) -> Option<String> {
        if !self.supervised {
            return Some(
                "This Yarvis instance doesn't run background work, so it won't start the server \
                 automatically."
                    .into(),
            );
        }
        if self.stopped_by_user {
            return Some(
                "You stopped the server, so it stays stopped until you press Start or restart \
                 Yarvis."
                    .into(),
            );
        }
        self.missing_models_notice.clone()
    }

    pub fn user_started(&mut self) {
        self.stopped_by_user = false;
        self.reset();
    }

    pub fn user_stopped(&mut self) {
        self.stopped_by_user = true;
        self.reset();
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    fn reset(&mut self) {
        self.generation.0 += 1;
        self.watched = None;
        self.start_wanted = false;
        self.crash = None;
        self.restarts = 0;
        self.missing_models_notice = None;
    }

    pub fn launched(&mut self) {
        self.watched = None;
        self.crash = None;
        self.missing_models_notice = None;
    }

    pub fn crashed(&mut self, crash: Crash) {
        if self.supervised && !self.stopped_by_user {
            self.crash = Some(crash);
        }
    }

    /// Asks for another try when a missing model is what held the start back.
    pub fn model_downloaded(&mut self) -> bool {
        let retry = self.missing_models_notice.is_some();
        self.start_wanted |= retry;
        retry
    }

    fn crash_is(&self, id: u64) -> bool {
        self.crash.as_ref().is_some_and(|c| c.id == id)
    }
}

/// Runs the supervisor for the rest of the process's life.
pub fn start(state: &AppState) {
    let processes = processes(state);
    tokio::spawn(async move { processes.speech_server.supervise().await });
}

impl LocalSpeechServer {
    async fn auto_start_enabled(&self) -> bool {
        match get_speech_server_settings(&self.settings).await {
            Ok(settings) => settings.auto_start,
            Err(e) => {
                tracing::warn!("[voice] the speechServer section can't be read: {e}");
                false
            }
        }
    }

    /// Starts the server in the background if the setting is on, the user
    /// didn't stop it, and this instance is the one that looks after it.
    pub async fn request_auto_start(&self) {
        if !self.auto_start_enabled().await {
            return;
        }
        {
            let mut inner = self.lock();
            if !inner.auto.supervised || inner.auto.stopped_by_user {
                return;
            }
            inner.auto.start_wanted = true;
        }
        self.wake.notify_one();
    }

    /// Drops a start or restart that hasn't happened yet, for when the setting
    /// is turned off. A running server is left running.
    pub fn cancel_auto_start(&self) {
        {
            let mut inner = self.lock();
            if let Some(crash) = inner.auto.crash.take() {
                inner.error = Some(crash.error);
            }
            inner.auto.reset();
        }
        self.wake.notify_one();
    }

    pub async fn supervise(&self) {
        {
            let mut inner = self.lock();
            inner.auto.supervised = true;
            // Shows as starting, rather than stopped, until the setting is read.
            inner.auto.deciding = true;
        }
        self.request_auto_start().await;
        loop {
            let crash = self.lock().auto.crash.clone();
            if let Some(crash) = crash {
                self.restart(crash).await;
                continue;
            }
            let (start_wanted, watching) = {
                let mut inner = self.lock();
                let start_wanted = std::mem::take(&mut inner.auto.start_wanted);
                inner.auto.deciding = start_wanted;
                (start_wanted, inner.auto.watched.is_some())
            };
            if start_wanted {
                self.start_unasked().await;
                self.lock().auto.deciding = false;
                continue;
            }
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(self.deps.timing.adopted_check), if watching => {
                    self.check_adopted().await;
                }
            }
        }
    }

    /// Starts the server unless there is a reason not to.
    async fn start_unasked(&self) {
        if let Err(e) = self.try_start_unasked().await {
            tracing::warn!("[voice] couldn't start the speech server automatically: {e}");
        }
    }

    async fn try_start_unasked(&self) -> Result<(), SectionError> {
        // Read before the setting, so turning it off afterwards is noticed.
        let generation = self.lock().auto.generation;
        let settings = get_speech_server_settings(&self.settings).await?;
        if !settings.auto_start || self.lock().child.is_some() {
            return Ok(());
        }
        if let Some(record) = self.adopted().await {
            let mut inner = self.lock();
            if inner.auto.generation == generation {
                inner.auto.watched = Some(record.pid);
            }
            return Ok(());
        }
        // Another instance's server may still be coming up, before the port
        // answers.
        if self.owner_of(settings.port).await.is_some() {
            return Ok(());
        }
        let notice = self.missing_models_notice(settings.port).await?;
        let models_ready = notice.is_none();
        {
            let mut inner = self.lock();
            if inner.auto.generation != generation {
                return Ok(());
            }
            inner.auto.missing_models_notice = notice;
        }
        if models_ready {
            self.launch(Some(generation)).await?;
        }
        Ok(())
    }

    /// Waits out the delay after a crash and starts the server again, or gives
    /// up once it has crashed too many times in a row.
    async fn restart(&self, crash: Crash) {
        if !self.auto_start_enabled().await {
            self.clear_crash(&crash);
            return;
        }
        let Some(delay) = self.schedule_restart(&crash) else {
            return;
        };
        let until = tokio::time::Instant::now() + delay;
        // Start, Stop and turning the setting off each clear the crash.
        while self.lock().auto.crash_is(crash.id) {
            if tokio::time::timeout_at(until, self.wake.notified())
                .await
                .is_err()
            {
                break;
            }
        }
        if self.lock().auto.crash_is(crash.id) {
            self.start_unasked().await;
            self.clear_crash(&crash);
        }
    }

    /// Counts the crash and says how long to wait, or `None` to not restart.
    fn schedule_restart(&self, crash: &Crash) -> Option<Duration> {
        let mut inner = self.lock();
        if !inner.auto.crash_is(crash.id) {
            return None;
        }
        if crash.uptime >= self.deps.timing.stable_after {
            inner.auto.restarts = 0;
        }
        if inner.auto.restarts >= MAX_RESTARTS {
            let error = format!(
                "{}. It kept crashing, so Yarvis stopped restarting it after {MAX_RESTARTS} \
                 tries. Press Start to try again.",
                crash.error
            );
            tracing::warn!("[voice] {error}");
            inner.error = Some(error);
            inner.auto.crash = None;
            inner.auto.restarts = 0;
            return None;
        }
        inner.auto.restarts += 1;
        let delay = self.deps.timing.first_delay * 2u32.pow(inner.auto.restarts - 1);
        let error = format!(
            "{}. Restarting in {} seconds (try {} of {MAX_RESTARTS}).",
            crash.error,
            delay.as_secs(),
            inner.auto.restarts
        );
        tracing::warn!("[voice] {error}");
        inner.error = Some(error);
        Some(delay)
    }

    /// Drops a crash nothing more will be done about, leaving its error to
    /// show. One a new launch already cleared is left alone.
    fn clear_crash(&self, crash: &Crash) {
        let mut inner = self.lock();
        if inner.auto.crash_is(crash.id) {
            inner.auto.crash = None;
            inner.error = Some(crash.error.clone());
        }
    }

    /// Reports a crash when the watched server is gone without the user
    /// stopping it.
    async fn check_adopted(&self) {
        let Some(pid) = self.lock().auto.watched else {
            return;
        };
        if self.adopted().await.is_some_and(|r| r.pid == pid) {
            return;
        }
        // The record outlives a check that `ps` failed, so the server is only
        // gone once its record is.
        let record = read_records(&self.deps.record_file).remove(&self.deps.instance);
        if record.is_some_and(|r| r.pid == pid) {
            return;
        }
        let mut inner = self.lock();
        if inner.auto.watched.take_if(|p| *p == pid).is_none() {
            return;
        }
        inner.next_id += 1;
        let crash = Crash {
            id: inner.next_id,
            error: "the speech server stopped unexpectedly".into(),
            // How long it ran isn't known, so it can't start a new count.
            uptime: Duration::ZERO,
        };
        inner.error = Some(crash.error.clone());
        inner.auto.crashed(crash);
    }

    /// What to tell the user when a model voice needs isn't on disk. mlx-audio
    /// would download it on first use, which the user hasn't agreed to, so the
    /// server isn't started unasked.
    async fn missing_models_notice(&self, port: u16) -> Result<Option<String>, SectionError> {
        let downloaded = |model: &str| self.model_state(model).state == DownloadState::Downloaded;
        let used = self.models_in_use(port).await?;
        if used.is_empty() {
            let any = LOCAL_SPEECH_MODELS.iter().any(|m| downloaded(m.id));
            return Ok((!any).then(|| {
                "Not started automatically: no speech model is downloaded yet. Download one \
                 under Models, or press Start."
                    .into()
            }));
        }
        let missing: Vec<String> = used
            .into_iter()
            // Anything else isn't a Hugging Face model, so it has no download.
            .filter(|m| assert_hub_model_id(m).is_ok() && !downloaded(m))
            .collect();
        // The Voice page offers a download only for the models it lists.
        let listed = missing
            .iter()
            .all(|m| LOCAL_SPEECH_MODELS.iter().any(|l| l.id == m));
        let what_to_do = if listed {
            "Download it under Models, or press Start and it downloads on first use."
        } else {
            "Press Start and it downloads on first use."
        };
        Ok((!missing.is_empty()).then(|| {
            format!(
                "Not started automatically: voice is set to use a model that isn't downloaded yet \
                 ({}). {what_to_do}",
                missing.join(", ")
            )
        }))
    }

    /// The models voice is set to use on the server at `port`.
    async fn models_in_use(&self, port: u16) -> Result<Vec<String>, SectionError> {
        let urls = ["127.0.0.1", "localhost"].map(|host| format!("http://{host}:{port}/v1"));
        let local: Vec<String> = list_custom_providers(&self.settings)
            .await?
            .into_iter()
            .filter(|row| urls.iter().any(|u| u == row.base_url.trim_end_matches('/')))
            .map(|row| format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id))
            .collect();
        let config = get_voice_config(&self.settings).await?;
        let tts = match get_voice_profile(&self.settings, &config.active_voice_id).await? {
            Some(voice) => (voice.provider, voice.model),
            None => (config.tts_provider, config.tts_model),
        };
        let mut models: Vec<String> = [(config.stt_provider, config.stt_model), tts]
            .into_iter()
            .filter(|(provider, model)| local.contains(provider) && !model.is_empty())
            .map(|(_, model)| model)
            .collect();
        models.dedup();
        Ok(models)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::features::custom_providers::{CustomProviderInput, create_custom_provider};
    use crate::features::voice::config::{VoiceConfigPatch, save_voice_config};
    use crate::features::voice::processes::{ChildEvent, ChildSink, ExitInfo};
    use crate::features::voice::profiles::{VoiceProfileInput, create_voice_profile};
    use crate::features::voice::server::{
        SpeechServerDeps, SpeechServerState, SpeechServerStatus, record_file,
        save_speech_server_settings,
    };
    use crate::settings::SettingsStore;
    use yarvis_llm::registry::CustomProviderApiKind;

    const SOPRANO: &str = "mlx-community/Soprano-1.1-80M-bf16";
    const WHISPER: &str = "mlx-community/whisper-large-v3-turbo-asr-fp16";
    const FIRST_PID: u32 = 2_147_483_000;

    /// The machine the fake speech server runs on.
    #[derive(Default)]
    struct World {
        spawned: Vec<(Vec<String>, ChildSink)>,
        /// Pids `ps` still finds.
        alive: Vec<u32>,
        killed: Vec<u32>,
        /// Command line of a program answering on the port.
        listener: Option<String>,
        uv_missing: bool,
        ps_fails: bool,
        ps_calls: usize,
    }

    struct Fixture {
        dir: tempfile::TempDir,
        settings: SettingsStore,
        world: Arc<Mutex<World>>,
        timing: RestartTiming,
    }

    impl Fixture {
        /// Auto start on, one model downloaded, and nothing on the port.
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let settings = SettingsStore::new(dir.path().join("settings.json"));
            save_speech_server_settings(&settings, None, Some(true))
                .await
                .unwrap();
            let fixture = Self {
                dir,
                settings,
                world: Arc::default(),
                timing: RestartTiming {
                    first_delay: Duration::from_millis(1),
                    stable_after: Duration::from_secs(600),
                    adopted_check: Duration::from_millis(10),
                },
            };
            fixture.download(SOPRANO);
            fixture
        }

        fn hub(&self) -> PathBuf {
            self.dir.path().join("hub")
        }

        fn download(&self, model: &str) {
            let folder = format!("models--{}/snapshots/abc", model.replace('/', "--"));
            std::fs::create_dir_all(self.hub().join(folder)).unwrap();
        }

        fn server(&self, instance: &str) -> Arc<LocalSpeechServer> {
            Arc::new(LocalSpeechServer::new(
                self.settings.clone(),
                self.deps(instance),
            ))
        }

        fn deps(&self, instance: &str) -> SpeechServerDeps {
            let world = || self.world.clone();
            let hub = self.hub();
            SpeechServerDeps {
                spawn: {
                    let world = world();
                    Arc::new(move |request, sink| {
                        let mut world = world.lock().unwrap();
                        world.spawned.push((request.args, sink));
                        if world.uv_missing {
                            return Err(std::io::ErrorKind::NotFound.into());
                        }
                        let pid = FIRST_PID + world.spawned.len() as u32;
                        world.alive.push(pid);
                        Ok(Some(pid))
                    })
                },
                probe: {
                    let world = world();
                    Arc::new(move |_| {
                        let answers = world.lock().unwrap().listener.is_some();
                        Box::pin(async move { answers })
                    })
                },
                hub_cache_dir: Arc::new(move || hub.clone()),
                process_start_time: {
                    let world = world();
                    Arc::new(move |pid| {
                        let mut world = world.lock().unwrap();
                        world.ps_calls += 1;
                        let alive = world.alive.contains(&pid);
                        let answer = if world.ps_fails {
                            Err(std::io::Error::other("ps failed"))
                        } else {
                            Ok(alive.then(|| "then".to_string()))
                        };
                        Box::pin(async move { answer })
                    })
                },
                listener_command: {
                    let world = world();
                    Arc::new(move |_| {
                        let command = world.lock().unwrap().listener.clone();
                        Box::pin(async move { command })
                    })
                },
                kill: {
                    let world = world();
                    Arc::new(move |pid| {
                        let mut world = world.lock().unwrap();
                        world.killed.push(pid);
                        world.alive.retain(|p| *p != pid);
                    })
                },
                instance: instance.into(),
                record_file: record_file(&self.settings),
                timing: self.timing,
            }
        }

        fn spawns(&self) -> usize {
            self.world.lock().unwrap().spawned.len()
        }

        /// Ends the newest child with `info`.
        fn exit(&self, info: ExitInfo) {
            let sink = {
                let mut world = self.world.lock().unwrap();
                world.alive.pop();
                world.spawned.last().unwrap().1.clone()
            };
            sink(ChildEvent::Exit(info));
        }

        /// Points voice at the local server with these models.
        async fn use_for_voice(&self, stt: &str, tts: &str) {
            let row = create_custom_provider(
                &self.settings,
                CustomProviderInput {
                    name: "Local speech".into(),
                    base_url: "http://127.0.0.1:8000/v1".into(),
                    api_kind: CustomProviderApiKind::Openai,
                    models: Vec::new(),
                    header_names: Vec::new(),
                },
            )
            .await
            .unwrap();
            let provider = Some(format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id));
            save_voice_config(
                &self.settings,
                VoiceConfigPatch {
                    stt_provider: provider.clone(),
                    stt_model: Some(stt.into()),
                    tts_provider: provider,
                    tts_model: Some(tts.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
    }

    /// Runs the server's supervisor until the test ends.
    struct Supervised(tokio::task::JoinHandle<()>);

    impl Drop for Supervised {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    fn supervise(server: &Arc<LocalSpeechServer>) -> Supervised {
        let server = server.clone();
        Supervised(tokio::spawn(async move { server.supervise().await }))
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..2_000 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Waits until the supervisor has nothing left to decide.
    async fn settled(server: &LocalSpeechServer) -> SpeechServerStatus {
        until("the supervisor to settle", || {
            let inner = server.lock();
            inner.auto.supervised && !inner.auto.is_starting()
        })
        .await;
        server.status().await.unwrap()
    }

    async fn wait_for_restart_delay(server: &LocalSpeechServer) {
        until("the restart delay", || {
            let error = server.lock().error.clone();
            error.is_some_and(|e| e.contains("Restarting in"))
        })
        .await;
    }

    async fn wait_for_spawns(fixture: &Fixture, count: usize) {
        until(&format!("{count} spawns"), || fixture.spawns() == count).await;
    }

    #[tokio::test]
    async fn starts_the_server_with_yarvis_when_the_setting_is_on() {
        let f = Fixture::new().await;
        let server = f.server("main");
        let _task = supervise(&server);
        wait_for_spawns(&f, 1).await;
        let status = settled(&server).await;
        assert_eq!(status.state, SpeechServerState::Starting);
        assert!(status.auto_start);
        assert_eq!(status.notice, None);
    }

    #[tokio::test]
    async fn is_off_until_the_user_turns_it_on_and_then_starts_at_once() {
        let f = Fixture::new().await;
        std::fs::remove_file(f.settings.path()).unwrap();
        let server = f.server("main");
        let _task = supervise(&server);
        until("the supervisor", || server.lock().auto.supervised).await;
        server.request_auto_start().await;
        let status = settled(&server).await;
        assert!(!status.auto_start);
        assert_eq!(status.state, SpeechServerState::Stopped);

        save_speech_server_settings(&f.settings, None, Some(true))
            .await
            .unwrap();
        server.request_auto_start().await;
        wait_for_spawns(&f, 1).await;
    }

    #[tokio::test]
    async fn an_instance_without_background_workers_starts_nothing_and_says_why() {
        let f = Fixture::new().await;
        let server = f.server("work");
        server.request_auto_start().await;
        let status = server.status().await.unwrap();
        assert_eq!(status.state, SpeechServerState::Stopped);
        assert!(status.notice.unwrap().contains("background work"));
        assert_eq!(f.spawns(), 0);
    }

    #[tokio::test]
    async fn restarts_after_crashes_then_gives_up_and_shows_the_error() {
        let f = Fixture::new().await;
        let server = f.server("main");
        let _task = supervise(&server);
        for spawn in 1..=(MAX_RESTARTS as usize + 1) {
            wait_for_spawns(&f, spawn).await;
            f.exit(ExitInfo::code(1));
        }
        let status = settled(&server).await;
        assert_eq!(status.state, SpeechServerState::Failed);
        let error = status.error.unwrap();
        assert!(error.contains("code 1"), "{error}");
        assert!(error.contains("after 5 tries"), "{error}");
        assert_eq!(f.spawns(), MAX_RESTARTS as usize + 1);

        server.start().await.unwrap();
        wait_for_spawns(&f, MAX_RESTARTS as usize + 2).await;
        f.exit(ExitInfo::code(1));
        wait_for_spawns(&f, MAX_RESTARTS as usize + 3).await;
    }

    #[tokio::test]
    async fn waits_longer_after_each_crash_and_says_so() {
        let mut f = Fixture::new().await;
        f.timing.first_delay = Duration::from_secs(3600);
        let server = f.server("main");
        let _task = supervise(&server);
        wait_for_spawns(&f, 1).await;
        server.lock().auto.restarts = 2;
        f.exit(ExitInfo::code(1));
        let waiting = || {
            let error = server.lock().error.clone();
            error.is_some_and(|e| e.contains("Restarting in 14400 seconds (try 3 of 5)"))
        };
        until("the third delay, four times the first", waiting).await;
        // Starting, so the page offers Stop during the wait.
        assert_eq!(
            server.status().await.unwrap().state,
            SpeechServerState::Starting
        );
    }

    #[tokio::test]
    async fn a_server_that_ran_a_while_starts_a_new_count() {
        let mut f = Fixture::new().await;
        f.timing.stable_after = Duration::ZERO;
        let server = f.server("main");
        let _task = supervise(&server);
        for spawn in 1..=(MAX_RESTARTS as usize + 3) {
            wait_for_spawns(&f, spawn).await;
            f.exit(ExitInfo::code(1));
        }
        wait_for_spawns(&f, MAX_RESTARTS as usize + 4).await;
    }

    #[tokio::test]
    async fn stop_during_the_wait_cancels_the_restart_and_holds_until_start() {
        let mut f = Fixture::new().await;
        f.timing.first_delay = Duration::from_secs(3600);
        let server = f.server("main");
        let _task = supervise(&server);
        wait_for_spawns(&f, 1).await;
        f.exit(ExitInfo::code(1));
        wait_for_restart_delay(&server).await;
        assert_eq!(
            server.stop().await.unwrap().state,
            SpeechServerState::Stopped
        );

        // Turning voice on or the setting on again doesn't undo a Stop.
        server.request_auto_start().await;
        let status = settled(&server).await;
        assert_eq!(status.state, SpeechServerState::Stopped);
        assert!(status.notice.unwrap().contains("You stopped the server"));
        assert_eq!(f.spawns(), 1);

        server.start().await.unwrap();
        assert_eq!(f.spawns(), 2);
    }

    #[tokio::test]
    async fn stop_ends_a_running_server_without_a_restart_and_yarvis_restarting_starts_it() {
        let f = Fixture::new().await;
        let server = f.server("main");
        let task = supervise(&server);
        wait_for_spawns(&f, 1).await;
        settled(&server).await;
        server.stop().await.unwrap();
        // SIGKILL would count as a crash if Stop hadn't asked for it.
        f.exit(ExitInfo {
            code: None,
            signal: Some(libc::SIGKILL),
        });
        assert_eq!(settled(&server).await.state, SpeechServerState::Stopped);
        assert_eq!(f.spawns(), 1);
        assert_eq!(f.world.lock().unwrap().killed, [FIRST_PID + 1]);

        drop(task);
        let next = f.server("main");
        let _task = supervise(&next);
        wait_for_spawns(&f, 2).await;
    }

    #[tokio::test]
    async fn turning_the_setting_off_cancels_a_restart_and_shows_the_crash() {
        let mut f = Fixture::new().await;
        f.timing.first_delay = Duration::from_secs(3600);
        let server = f.server("main");
        let _task = supervise(&server);
        wait_for_spawns(&f, 1).await;
        f.exit(ExitInfo::code(3));
        wait_for_restart_delay(&server).await;
        save_speech_server_settings(&f.settings, None, Some(false))
            .await
            .unwrap();
        server.cancel_auto_start();
        let status = settled(&server).await;
        assert_eq!(status.state, SpeechServerState::Failed);
        assert_eq!(
            status.error.as_deref(),
            Some("the speech server exited (code 3); see its log")
        );
    }

    #[tokio::test]
    async fn doesnt_restart_a_server_ended_on_purpose() {
        let sigterm = ExitInfo {
            code: None,
            signal: Some(libc::SIGTERM),
        };
        // uvx turns its child's SIGTERM into 143.
        for info in [sigterm, ExitInfo::code(143), ExitInfo::code(0)] {
            let f = Fixture::new().await;
            let server = f.server("main");
            let _task = supervise(&server);
            wait_for_spawns(&f, 1).await;
            settled(&server).await;
            f.exit(info);
            let status = settled(&server).await;
            assert_eq!(status.state, SpeechServerState::Stopped, "{info:?}");
            assert_eq!(status.error, None);
            assert_eq!(f.spawns(), 1);
        }
    }

    #[tokio::test]
    async fn doesnt_retry_when_uv_is_missing() {
        let f = Fixture::new().await;
        f.world.lock().unwrap().uv_missing = true;
        let server = f.server("main");
        let _task = supervise(&server);
        wait_for_spawns(&f, 1).await;
        let status = settled(&server).await;
        assert_eq!(status.state, SpeechServerState::Failed);
        assert!(status.error.unwrap().contains("brew install uv"));
        assert_eq!(f.spawns(), 1);
    }

    #[tokio::test]
    async fn leaves_a_server_already_on_the_port_alone() {
        for (listener, state) in [
            ("python -m mlx_audio.server", SpeechServerState::External),
            ("node vite --port 8000", SpeechServerState::Occupied),
        ] {
            let f = Fixture::new().await;
            f.world.lock().unwrap().listener = Some(listener.into());
            let server = f.server("main");
            let _task = supervise(&server);
            until("the supervisor", || server.lock().auto.supervised).await;
            assert_eq!(settled(&server).await.state, state);
            assert!(f.world.lock().unwrap().killed.is_empty());

            f.world.lock().unwrap().listener = None;
            assert_eq!(settled(&server).await.state, SpeechServerState::Stopped);
            assert_eq!(f.spawns(), 0);
        }
    }

    #[tokio::test]
    async fn doesnt_start_beside_another_instances_server_that_isnt_answering_yet() {
        let f = Fixture::new().await;
        f.server("work").start().await.unwrap();
        let server = f.server("main");
        let _task = supervise(&server);
        until("the supervisor", || server.lock().auto.supervised).await;
        settled(&server).await;
        assert_eq!(f.spawns(), 1);
    }

    #[tokio::test]
    async fn adopts_the_server_a_crash_of_yarvis_left_and_replaces_it_when_it_dies() {
        let f = Fixture::new().await;
        f.server("main").start().await.unwrap();
        let server = f.server("main");
        let _task = supervise(&server);
        until("the server to be adopted", || {
            server.lock().adopted_pid == Some(FIRST_PID + 1)
        })
        .await;
        settled(&server).await;
        assert_eq!(f.spawns(), 1);

        f.world.lock().unwrap().alive.clear();
        wait_for_spawns(&f, 2).await;
        assert!(f.world.lock().unwrap().killed.is_empty());
    }

    #[tokio::test]
    async fn names_a_missing_model_instead_of_downloading_it_and_starts_once_the_user_does() {
        let f = Fixture::new().await;
        f.use_for_voice(WHISPER, SOPRANO).await;
        let server = f.server("main");
        let _task = supervise(&server);
        until("the notice", || {
            server.lock().auto.missing_models_notice.is_some()
        })
        .await;
        let status = settled(&server).await;
        assert_eq!(status.state, SpeechServerState::Stopped);
        let notice = status.notice.unwrap();
        assert!(notice.contains(WHISPER), "{notice}");
        assert!(!notice.contains(SOPRANO), "{notice}");
        assert_eq!(f.spawns(), 0);

        server.download(WHISPER).unwrap();
        f.download(WHISPER);
        f.exit(ExitInfo::code(0));
        wait_for_spawns(&f, 2).await;
        let args = f.world.lock().unwrap().spawned[1].0.clone();
        assert!(
            args.iter().any(|a| a.contains("/speech_server.")),
            "{args:?}"
        );
    }

    #[tokio::test]
    async fn says_when_no_model_is_downloaded_at_all() {
        let f = Fixture::new().await;
        std::fs::remove_dir_all(f.hub()).unwrap();
        let server = f.server("main");
        let _task = supervise(&server);
        until("the notice", || {
            server.lock().auto.missing_models_notice.is_some()
        })
        .await;
        let status = settled(&server).await;
        assert!(status.notice.unwrap().contains("no speech model"));
        assert_eq!(f.spawns(), 0);
    }

    #[tokio::test]
    async fn turning_voice_on_tries_again_after_the_restarts_ran_out() {
        let f = Fixture::new().await;
        let server = f.server("main");
        let _task = supervise(&server);
        for spawn in 1..=(MAX_RESTARTS as usize + 1) {
            wait_for_spawns(&f, spawn).await;
            f.exit(ExitInfo::code(1));
        }
        assert_eq!(settled(&server).await.state, SpeechServerState::Failed);
        server.request_auto_start().await;
        wait_for_spawns(&f, MAX_RESTARTS as usize + 2).await;
    }

    #[tokio::test]
    async fn keeps_the_port_when_only_the_setting_changes() {
        let f = Fixture::new().await;
        save_speech_server_settings(&f.settings, Some(9000), None)
            .await
            .unwrap();
        let saved = save_speech_server_settings(&f.settings, None, Some(false))
            .await
            .unwrap();
        assert_eq!((saved.port, saved.auto_start), (9000, false));
    }

    async fn adopted(f: &Fixture) -> (Arc<LocalSpeechServer>, Supervised) {
        f.server("main").start().await.unwrap();
        let server = f.server("main");
        let task = supervise(&server);
        until("the server to be watched", || {
            server.lock().auto.watched.is_some()
        })
        .await;
        settled(&server).await;
        (server, task)
    }

    /// Waits for `count` more looks at a recorded process.
    async fn wait_for_checks(f: &Fixture, count: usize) {
        let before = f.world.lock().unwrap().ps_calls;
        until("the adopted server's checks", || {
            f.world.lock().unwrap().ps_calls >= before + count
        })
        .await;
    }

    #[tokio::test]
    async fn stopping_an_adopted_server_isnt_taken_for_a_crash() {
        let f = Fixture::new().await;
        let (server, _task) = adopted(&f).await;
        server.stop().await.unwrap();
        assert_eq!(server.lock().auto.watched, None);
        let status = settled(&server).await;
        assert_eq!(status.state, SpeechServerState::Stopped);
        assert_eq!(status.error, None);
        assert_eq!(f.world.lock().unwrap().killed, [FIRST_PID + 1]);
        assert_eq!(f.spawns(), 1);
    }

    #[tokio::test]
    async fn a_failed_process_check_isnt_taken_for_a_crash() {
        let f = Fixture::new().await;
        let (server, _task) = adopted(&f).await;
        f.world.lock().unwrap().ps_fails = true;
        wait_for_checks(&f, 3).await;
        assert!(server.lock().auto.watched.is_some());
        assert_eq!(f.spawns(), 1);
    }

    /// Holds a launch at its port probe, runs `meanwhile`, then lets it go.
    async fn during_a_launch(f: &Fixture, meanwhile: impl AsyncFnOnce(&LocalSpeechServer)) {
        let probing = Arc::new(tokio::sync::Semaphore::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let mut deps = f.deps("main");
        deps.probe = {
            let (probing, release) = (probing.clone(), release.clone());
            Arc::new(move |_| {
                let (probing, release) = (probing.clone(), release.clone());
                Box::pin(async move {
                    probing.add_permits(1);
                    let _ = release.acquire().await;
                    false
                })
            })
        };
        let server = Arc::new(LocalSpeechServer::new(f.settings.clone(), deps));
        let _task = supervise(&server);
        let _ = probing.acquire().await.unwrap();
        meanwhile(&server).await;
        release.close();
        settled(&server).await;
        assert_eq!(f.spawns(), 0);
    }

    #[tokio::test]
    async fn stop_or_turning_the_setting_off_wins_over_a_launch_in_progress() {
        let f = Fixture::new().await;
        // What Stop does first, without its own wait on the held probe.
        during_a_launch(&f, async |server| server.lock().auto.user_stopped()).await;

        let f = Fixture::new().await;
        during_a_launch(&f, async |server| {
            save_speech_server_settings(&f.settings, None, Some(false))
                .await
                .unwrap();
            server.cancel_auto_start();
        })
        .await;
    }

    #[tokio::test]
    async fn checks_the_active_saved_voices_model() {
        const CLONER: &str = "someone/another-cloner";
        let f = Fixture::new().await;
        f.download(WHISPER);
        f.use_for_voice(WHISPER, SOPRANO).await;
        let provider = get_voice_config(&f.settings).await.unwrap().tts_provider;
        let voice = create_voice_profile(
            &f.settings,
            VoiceProfileInput {
                name: "Narrator".into(),
                provider,
                model: CLONER.into(),
                voice: String::new(),
                ref_audio_mode: Default::default(),
                extras: Default::default(),
            },
        )
        .await
        .unwrap()
        .unwrap();
        save_voice_config(
            &f.settings,
            VoiceConfigPatch {
                active_voice_id: Some(voice.id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let server = f.server("main");
        let _task = supervise(&server);
        until("the notice", || {
            server.lock().auto.missing_models_notice.is_some()
        })
        .await;
        let notice = settled(&server).await.notice.unwrap();
        assert!(notice.contains(CLONER), "{notice}");
        // The Voice page has no Download button for it.
        assert!(!notice.contains("under Models"), "{notice}");
        assert_eq!(f.spawns(), 0);
    }

    #[tokio::test]
    async fn a_model_whose_download_was_cut_off_counts_as_missing() {
        let f = Fixture::new().await;
        let blobs = f
            .hub()
            .join("models--mlx-community--Soprano-1.1-80M-bf16/blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join("0a1b.incomplete"), "").unwrap();
        let server = f.server("main");
        let _task = supervise(&server);
        until("the notice", || {
            server.lock().auto.missing_models_notice.is_some()
        })
        .await;
        assert_eq!(settled(&server).await.state, SpeechServerState::Stopped);
        assert_eq!(f.spawns(), 0);
    }
}
