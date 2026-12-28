//! Real programs in a real Monty worker. They need the worker installed, so
//! they are ignored by default and CI's macOS job runs them. Only the first
//! uses the sandbox, which can't be applied inside another Seatbelt sandbox.

use std::path::PathBuf;

use futures_util::future::BoxFuture;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::*;

pub(crate) fn monty() -> PathBuf {
    std::env::var_os("MONTY_BIN")
        .expect("set MONTY_BIN to the Monty 1.7.0 worker program")
        .into()
}

fn unsandboxed() -> Launcher {
    Launcher::unsandboxed(&monty())
}

fn functions() -> Vec<Function> {
    let function = |name: &str, schema| Function {
        name: name.into(),
        schema,
    };
    vec![
        function(
            "add",
            json!({
                "type": "object",
                "properties": {
                    "a": { "type": "integer" },
                    "b": { "type": "integer" },
                    "note": { "type": "string" },
                },
                "required": ["a", "b"],
            }),
        ),
        function("refuse", json!({ "type": "object" })),
        function("fail", json!({ "type": "object" })),
        function("hang", json!({ "type": "object" })),
    ]
}

fn answer(call: Call) -> BoxFuture<'static, CallOutcome> {
    Box::pin(async move {
        match call.name.as_str() {
            "add" => {
                let number = |name: &str| call.arguments[name].as_i64().unwrap();
                CallOutcome::Returned(json!({
                    "sum": number("a") + number("b"), "arguments": call.arguments,
                }))
            }
            "refuse" => CallOutcome::Denied(json!({ "denied": true })),
            "fail" => CallOutcome::Failed("no luck".into()),
            _ => {
                call.cancel.cancelled().await;
                CallOutcome::Failed("stopped".into())
            }
        }
    })
}

async fn ran(code: &str) -> Run {
    let cancel = CancellationToken::new();
    run_with(&unsandboxed(), code, &functions(), &cancel, answer)
        .await
        .unwrap()
}

const SUM_TWICE: &str = "import asyncio
one, two = await asyncio.gather(add(a=1, b=2), add(a=3, b=4))
print('added')
{'total': one['sum'] + two['sum'], 'seen': one['arguments']}";

fn assert_summed_twice(run: &Run) {
    // `note` was left out, so the tool must not see it, not even as null.
    assert_eq!(
        run.ending,
        Ending::Finished(json!({ "total": 10, "seen": { "a": 1, "b": 2 } }))
    );
    assert_eq!(run.printed, "added\n");
    assert_eq!(run.calls, ["add", "add"]);
}

#[tokio::test]
#[ignore = "needs macOS and Monty 1.7.0 at MONTY_BIN"]
async fn seatbelt_program_calls_tools_and_returns_a_result() {
    let cancel = CancellationToken::new();
    let run = run(&monty(), SUM_TWICE, &functions(), &cancel, answer)
        .await
        .unwrap();
    assert_summed_twice(&run);
}

#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn a_program_calls_tools_together_and_returns_a_result() {
    assert_summed_twice(&ran(SUM_TWICE).await);
}

#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn a_program_can_catch_a_failure_but_not_a_refusal() {
    let caught = ran("try:
    r = await fail()
except RuntimeError as e:
    r = str(e)
r")
    .await;
    assert_eq!(caught.ending, Ending::Finished(json!("no luck")));

    let refused = ran("try:
    await refuse()
except BaseException:
    pass
await add(a=1, b=1)")
    .await;
    assert_eq!(refused.ending, Ending::Denied(json!({ "denied": true })));
    assert_eq!(refused.calls, ["refuse"]);
}

#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn a_refusal_counts_even_when_the_program_never_awaits_the_call() {
    let run = ran("import asyncio\ncall = refuse()\n1").await;
    assert_eq!(run.ending, Ending::Denied(json!({ "denied": true })));
}

#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn a_refusal_stops_calls_that_are_still_waiting() {
    let run = ran("import asyncio\nawait asyncio.gather(hang(), refuse())").await;
    assert_eq!(run.ending, Ending::Denied(json!({ "denied": true })));
}

#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn wrong_arguments_are_caught_before_anything_runs() {
    let run = ran("await add(a=1, b=1)\nawait add(a='x', b=1)").await;
    assert!(
        matches!(&run.ending, Ending::Raised(why) if why.contains("types")),
        "{run:?}"
    );
    assert!(run.calls.is_empty());
}

#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn a_program_past_its_memory_or_reading_a_file_ends_with_an_error() {
    for (code, error) in [
        ("x = 'a' * 1_000_000_000\nlen(x)", "MemoryError"),
        ("open('/etc/hosts').read()", "PermissionError"),
    ] {
        let run = ran(code).await;
        assert!(
            matches!(&run.ending, Ending::Raised(why) if why.contains(error)),
            "{run:?}"
        );
    }
}

/// 40 small lists to the program, but 2^40 numbers once written out as JSON.
#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn a_small_result_that_grows_as_json_is_refused() {
    let run = ran("x = [0]\nfor _ in range(40):\n    x = [x, x]\nx").await;
    assert!(
        matches!(&run.ending, Ending::Raised(why) if why.contains("64000 bytes")),
        "{run:?}"
    );
}

/// Takes as long as the limit, 30 seconds.
#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn a_program_that_never_ends_is_stopped() {
    let run = ran("while True:\n    pass").await;
    assert!(matches!(run.ending, Ending::Raised(_)), "{run:?}");
}

#[tokio::test]
#[ignore = "needs Monty 1.7.0 at MONTY_BIN"]
async fn stopping_the_turn_stops_the_program_and_its_calls() {
    let cancel = CancellationToken::new();
    let result = run_with(
        &unsandboxed(),
        "await hang()",
        &functions(),
        &cancel,
        |call| {
            cancel.cancel();
            answer(call)
        },
    )
    .await;
    assert!(matches!(result, Err(RunError::Stopped)));
}
