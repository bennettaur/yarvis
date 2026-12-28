//! Code mode: runs a short Python program the assistant wrote, whose functions
//! are its tools.
//!
//! The program runs in a [Monty](https://github.com/pydantic/monty) worker
//! process under a Seatbelt profile. It reaches nothing but the functions it is
//! given: each call pauses the program and comes back here, and the caller
//! decides what runs. The caller's approval rules therefore apply to each call.

mod launcher;
mod signature;
mod value;
#[cfg(test)]
mod worker_tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use monty_pool::{
    Checkout, Pool, PoolConfig, PoolError, ReplConfig, ResumeValue, TurnEvent, on_print_sync,
};
use monty_types::{
    CallArgs, ExcType, MontyException, MontyObject, NameLookupResult, OsPolicy, ResourceLimits,
    SandboxTimeZone, SleepMode,
};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

pub use launcher::MONTY_VERSION;
pub use signature::signature;

use launcher::Launcher;

// Limits on a program nobody has read. Memory and time are the ones Pydantic's
// own code mode uses.
const MAX_MEMORY: usize = 256 * 1024 * 1024;
/// Time the program itself runs. Waiting for a tool or an approval is not counted.
const MAX_RUN_TIME: Duration = Duration::from_secs(30);
/// Kills a worker that runs this long without pausing or ending, in case it
/// doesn't stop itself at [`MAX_RUN_TIME`].
const WORKER_TIMEOUT: Duration = Duration::from_secs(35);
/// Ends a program that keeps calling tools, whose waiting [`MAX_RUN_TIME`]
/// doesn't count. Monty pauses for each call and again for its answer, so this
/// is at most 500 calls. Other things pause it too, so the model is told 400.
/// Monty's own default is the same, but a later version could change it.
const MAX_PAUSES: usize = 1000;
/// Printed text, the result and an error's text each go into the conversation,
/// so none can fill it. The same size as a sandboxed test run's output.
const MAX_OUTPUT_BYTES: usize = 64_000;

/// A tool the program can call.
#[derive(Debug, Clone)]
pub struct Function {
    /// A valid Python name.
    pub name: String,
    /// JSON Schema of the arguments.
    pub schema: Value,
}

/// One call the program made.
#[derive(Debug)]
pub struct Call {
    pub name: String,
    /// Counts from 1, in the order the program made its calls.
    pub number: usize,
    /// Holds only what the program passed, so an argument it left out stays
    /// different from one it set to `None`.
    pub arguments: Value,
    /// Fires when the turn is stopped, or the program fails or is refused while
    /// this call runs. A program that finishes waits for it.
    pub cancel: CancellationToken,
}

/// How one call ended.
#[derive(Debug)]
pub enum CallOutcome {
    Returned(Value),
    /// Raises `ValueError` in the program.
    InvalidInput(String),
    /// Raises `RuntimeError` in the program.
    Failed(String),
    /// The call wasn't allowed. Ends the program, which can't catch it.
    Denied(Value),
}

#[derive(Debug, PartialEq)]
pub enum Ending {
    /// The value of the program's last expression.
    Finished(Value),
    /// An uncaught exception, a limit or a failed type check, as text for the model.
    Raised(String),
    /// A call was refused. Holds what the tool answered.
    Denied(Value),
}

#[derive(Debug)]
pub struct Run {
    pub ending: Ending,
    pub printed: String,
    /// The name of every call the program made, in order. Some may not have run,
    /// if the program failed or was refused first.
    pub calls: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("Monty isn't installed at {}", .0.display())]
    NotInstalled(PathBuf),
    #[error("Monty is version {0}, but code mode needs {MONTY_VERSION}")]
    WrongVersion(String),
    #[error("{0}")]
    Worker(String),
    /// Holds what the worker or its pool said. A worker that was taken over
    /// could write anything there, so it is for a log and never the model.
    #[error("the Monty worker failed")]
    Crashed(String),
    #[error("the turn was stopped")]
    Stopped,
}

/// Fails unless `monty` is the right version and starts in its sandbox.
pub async fn check(monty: &Path) -> Result<(), RunError> {
    Launcher::new(monty)?.check_version().await
}

/// Runs `code` with `functions`, passing each call it makes to `answer`.
/// `monty` is the worker program. `cancel` stops the program and its calls.
pub async fn run<'a>(
    monty: &Path,
    code: &str,
    functions: &[Function],
    cancel: &CancellationToken,
    answer: impl Fn(Call) -> BoxFuture<'a, CallOutcome> + Send + Sync,
) -> Result<Run, RunError> {
    let launcher = Launcher::new(monty)?;
    launcher.check_version().await?;
    run_with(&launcher, code, functions, cancel, answer).await
}

/// [`run`] without the version check. Only a [`Launcher`] can start a worker, so
/// none runs outside the sandbox, except in tests.
async fn run_with<'a>(
    launcher: &Launcher,
    code: &str,
    functions: &[Function],
    cancel: &CancellationToken,
    answer: impl Fn(Call) -> BoxFuture<'a, CallOutcome> + Send + Sync,
) -> Result<Run, RunError> {
    let mut config = PoolConfig::subprocess(&launcher.script);
    // One worker per program, so nothing carries over to the next one.
    config.min_processes = 0;
    config.max_processes = 1;
    config.request_timeout = Some(WORKER_TIMEOUT);
    config.max_decode_bytes = MAX_MEMORY;
    let pool = Pool::new(config).await.map_err(worker_error)?;
    let mut checkout = pool
        .checkout(&repl(functions))
        .await
        .map_err(worker_error)?;

    let printed = Arc::new(Mutex::new(String::new()));
    let mut calls = Calls {
        answer: &answer,
        cancel: cancel.child_token(),
        running: FuturesUnordered::new(),
        done: HashMap::new(),
        names: Vec::new(),
    };
    let ending = tokio::select! {
        ending = drive(&mut checkout, code, functions, &mut calls, &printed) => ending,
        () = cancel.cancelled() => Err(RunError::Stopped),
    };
    checkout.terminate().await;
    pool.close().await;

    let ending = calls.settle(ending).await?;
    let printed = std::mem::take(&mut *lock(&printed));
    Ok(Run {
        ending,
        printed,
        calls: calls.names,
    })
}

fn repl(functions: &[Function]) -> ReplConfig {
    let mut stubs = signature::STUB_IMPORTS.to_string();
    for function in functions {
        stubs.push_str(&signature(function));
        stubs.push('\n');
    }
    ReplConfig {
        limits: Some(
            ResourceLimits::default()
                .max_memory(MAX_MEMORY)
                .max_feed_duration(MAX_RUN_TIME)
                .max_suspensions(MAX_PAUSES),
        ),
        type_check: true,
        type_check_stubs: Some(stubs),
        os_policy: OsPolicy {
            // "Today" in a program is the user's today.
            timezone: SandboxTimeZone::Fixed {
                offset_seconds: chrono::Local::now().offset().local_minus_utc(),
                name: None,
            },
            sleep: SleepMode::Zero,
            ..OsPolicy::default()
        },
        ..ReplConfig::default()
    }
}

/// A program's calls: those still to be answered, and the names of all of them.
struct Calls<'a, 'b, A> {
    answer: &'b A,
    cancel: CancellationToken,
    running: FuturesUnordered<BoxFuture<'a, (u32, CallOutcome)>>,
    /// Finished calls the program isn't waiting for yet.
    done: HashMap<u32, CallOutcome>,
    names: Vec<String>,
}

impl<'a, A: Fn(Call) -> BoxFuture<'a, CallOutcome>> Calls<'a, '_, A> {
    fn queue(&mut self, id: u32, name: String, arguments: Value) {
        self.names.push(name.clone());
        let outcome = (self.answer)(Call {
            name,
            number: self.names.len(),
            arguments,
            cancel: self.cancel.clone(),
        });
        let cancel = self.cancel.clone();
        self.running.push(Box::pin(async move {
            // Nothing polls this until the program waits or ends. If it failed
            // or was stopped by then, the call must not run at all.
            if cancel.is_cancelled() {
                return (id, CallOutcome::Failed("the program was stopped".into()));
            }
            (id, outcome.await)
        }));
    }

    /// The next of `wanted` to finish, or the refusal that ends the program.
    async fn next_of(&mut self, wanted: &[u32]) -> Result<(u32, CallOutcome), Stop> {
        loop {
            for id in wanted {
                if let Some(outcome) = self.done.remove(id) {
                    return Ok((*id, outcome));
                }
            }
            match self.running.next().await {
                Some((_, CallOutcome::Denied(answer))) => return Err(Stop::Denied(answer)),
                Some((id, outcome)) => {
                    self.done.insert(id, outcome);
                }
                None => return Err(Stop::NothingRunning),
            }
        }
    }

    /// Waits for calls still running, so none is dropped half done, and cancels
    /// them first unless the program finished. A program that finished without
    /// awaiting a call still ends as refused if that call was.
    async fn settle(&mut self, ending: Result<Ending, RunError>) -> Result<Ending, RunError> {
        let finished = matches!(ending, Ok(Ending::Finished(_)));
        if !finished {
            self.cancel.cancel();
        }
        let mut refused = None;
        while let Some((_, outcome)) = self.running.next().await {
            if let CallOutcome::Denied(answer) = outcome {
                refused.get_or_insert(answer);
            }
        }
        match refused {
            Some(answer) if finished => Ok(Ending::Denied(answer)),
            _ => ending,
        }
    }
}

/// Why a waiting program can't go on.
enum Stop {
    Denied(Value),
    NothingRunning,
}

async fn drive<'a, A: Fn(Call) -> BoxFuture<'a, CallOutcome>>(
    checkout: &mut Checkout,
    code: &str,
    functions: &[Function],
    calls: &mut Calls<'a, '_, A>,
    printed: &Arc<Mutex<String>>,
) -> Result<Ending, RunError> {
    let sink = printed.clone();
    let mut on_print = on_print_sync(move |_, text| push_capped(&mut lock(&sink), text));
    // An event with an `object_id` is about an attribute of a host object. A
    // program is given none, so only a plain name can be a tool.
    let known = |name: &str| functions.iter().any(|f| f.name == name);

    let mut turn = checkout
        .feed(code, vec![], vec![], false, &mut on_print)
        .await;
    loop {
        let event = match turn {
            Ok(event) => event,
            Err(error) => return ended_by(error),
        };
        turn = match event {
            TurnEvent::Complete(result) => return Ok(finished(&result)),
            TurnEvent::NameLookup {
                name, object_id, ..
            } => {
                let found = (object_id.is_none() && known(&name))
                    .then(|| MontyObject::async_function(name, None));
                checkout
                    .resume_name_lookup(NameLookupResult::from(found), &mut on_print)
                    .await
            }
            TurnEvent::FunctionCall {
                function_name,
                args,
                call_id,
                object_id,
                ..
            } => {
                let reply = if object_id.is_some() || !known(&function_name) {
                    ResumeValue::NotFound
                } else {
                    match arguments(&args) {
                        Ok(arguments) => {
                            calls.queue(call_id, function_name, arguments);
                            ResumeValue::Future
                        }
                        Err(why) => ResumeValue::Error(MontyException::new(
                            ExcType::TypeError,
                            Some(format!("{function_name}: {why}")),
                        )),
                    }
                };
                checkout.resume(reply, &mut on_print).await
            }
            // Files, the environment and imports from the host: none exist here.
            TurnEvent::OsCall { .. } => {
                checkout
                    .resume(ResumeValue::NotHandled, &mut on_print)
                    .await
            }
            TurnEvent::ResolveFutures {
                pending_call_ids, ..
            } => match calls.next_of(&pending_call_ids).await {
                Ok((id, outcome)) => {
                    checkout
                        .resume_futures(vec![(id, reply(outcome))], &mut on_print)
                        .await
                }
                Err(Stop::Denied(answer)) => return Ok(Ending::Denied(answer)),
                Err(Stop::NothingRunning) => {
                    return Err(RunError::Worker(
                        "the Monty worker waited for a call that was never made".into(),
                    ));
                }
            },
        };
    }
}

fn arguments(args: &CallArgs) -> Result<Value, String> {
    if args.args().len() > 0 {
        return Err("pass every argument by name".into());
    }
    let mut map = Map::new();
    for (key, value) in args.kwargs() {
        let key = key.as_str().ok_or("argument names must be strings")?;
        let value = value::to_json(value).map_err(|why| format!("{key}: {why}"))?;
        map.insert(key.to_string(), value);
    }
    Ok(Value::Object(map))
}

/// A finished call as the program sees it. [`Calls::next_of`] ends the program
/// on a refusal, so one never gets here.
fn reply(outcome: CallOutcome) -> ResumeValue {
    let (kind, message) = match outcome {
        CallOutcome::Returned(result) => match value::from_json(&result) {
            Ok(result) => return ResumeValue::Return(result),
            Err(why) => (
                ExcType::RuntimeError,
                format!("the call worked, but its result can't be read here: {why}"),
            ),
        },
        CallOutcome::InvalidInput(why) => (ExcType::ValueError, why),
        CallOutcome::Failed(why) => (ExcType::RuntimeError, why),
        CallOutcome::Denied(_) => (ExcType::RuntimeError, "the call wasn't allowed".into()),
    };
    ResumeValue::Error(MontyException::new(kind, Some(message)))
}

fn finished(result: &MontyObject) -> Ending {
    match value::to_json(result.as_ref()) {
        Err(why) => Ending::Raised(format!(
            "The program ran to its end, but its result can't be returned: {why}"
        )),
        Ok(value) => Ending::Finished(value),
    }
}

/// What the program did wrong is for the model to fix. A worker that broke
/// isn't, so that one is an error.
fn ended_by(error: PoolError) -> Result<Ending, RunError> {
    match error {
        PoolError::Runtime(exception) => Ok(Ending::Raised(capped(&exception.to_string()))),
        PoolError::Typing(problems) => Ok(Ending::Raised(capped(&format!(
            "The program didn't run, because its types don't check:\n{problems}"
        )))),
        PoolError::Timeout { .. } => Ok(Ending::Raised(format!(
            "The program ran for more than {} seconds and was stopped.",
            MAX_RUN_TIME.as_secs()
        ))),
        other => Err(worker_error(other)),
    }
}

fn worker_error(error: PoolError) -> RunError {
    RunError::Crashed(capped(&error.to_string()))
}

fn lock(text: &Mutex<String>) -> MutexGuard<'_, String> {
    text.lock().unwrap_or_else(|e| e.into_inner())
}

/// Adds `text` until the total reaches [`MAX_OUTPUT_BYTES`], then drops the rest.
fn push_capped(printed: &mut String, text: &str) {
    const CUT: &str = "\n[cut here]";
    if printed.ends_with(CUT) {
        return;
    }
    let room = MAX_OUTPUT_BYTES.saturating_sub(printed.len());
    if text.len() <= room {
        printed.push_str(text);
        return;
    }
    printed.push_str(&text[..text.floor_char_boundary(room)]);
    printed.push_str(CUT);
}

fn capped(text: &str) -> String {
    let mut cut = String::new();
    push_capped(&mut cut, text);
    cut
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_failed_workers_words_are_kept_for_the_log_only() {
        let Err(error) = ended_by(PoolError::Spawn("made-up words".into())) else {
            panic!("a worker that failed isn't a program's ending");
        };
        assert!(!error.to_string().contains("made-up"));
        assert!(matches!(error, RunError::Crashed(detail) if detail.contains("made-up words")));
    }

    #[test]
    fn printed_text_is_cut_once_at_the_limit() {
        let mut printed = "a".repeat(MAX_OUTPUT_BYTES - 1);
        push_capped(&mut printed, "é");
        push_capped(&mut printed, "more");
        assert!(printed.ends_with("a\n[cut here]"));
    }

    #[test]
    fn a_result_past_the_limit_is_refused() {
        let big = MontyObject::string("a".repeat(MAX_OUTPUT_BYTES));
        assert!(matches!(finished(&big), Ending::Raised(why) if why.contains("64000 bytes")));
        assert_eq!(finished(&MontyObject::int(3)), Ending::Finished(json!(3)));
    }
}
