//! When a check has nothing to look at. The malicious-intent and rollout checks
//! ask questions most changes can't raise, so fixed rules decide from the diff
//! whether an agent is worth starting. The report says which check wasn't
//! needed and why, and running the check again starts the agent anyway.

use std::sync::LazyLock;

use regex::Regex;

use super::tripwires::Tripped;

/// Files whose change can break a deploy or a rollback, whatever they contain.
static ROLLOUT_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (^|/)(migrations?|migrate|alembic|db|database|schemas?|flags?|workflows?|activities|workers?|jobs?|queues?|tasks?|consumers?|producers?|events?|messages?|models?|entit(y|ies)|routes?|controllers?|api|config|deploy(ments?)?|helm|charts?|k8s|kubernetes|terraform|infra|\.github|\.circleci)/
        | (^|[/_.-])(migrations?|schemas?|models?|entit(y|ies)|routes?|controllers?|api|workflows?|workers?|jobs?|queues?|events?|flags?|settings|config(uration)?)[^/]*$
        | \.(sql|prisma|proto|graphqls?|avsc|tf|hcl|toml|ya?ml|ini|properties)$
        | (^|/)(openapi|swagger)[^/]*$
        | (^|/)(Dockerfile|docker-compose|Procfile|Jenkinsfile)[^/]*$",
    )
    .expect("rollout path pattern")
});

/// Changed lines that store data, pass it to another process, or read a flag or setting.
static ROLLOUT_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(alter|create|drop|truncate)\s+(table|index|type|column|unique|view)\b
        | \b(insert\s+into|on\s+conflict)\b
        | \bColumn\( | \bmodels\.\w+(Field|Key)\( | \bmapped_column\(
        | flags?(\b|_) | (\b|_)flag | launch_?darkly | is_?enabled | _enabled\b | \bvariation\(
        | \benv(iron)?\b | getenv | settings? | config
        | enqueue | perform_(async|later|in|at)\b | \.delay\( | apply_async | publish | queue
        | producer | consumer | kafka | \bsqs | \btopic
        | workflow | \bactivity | migrat
        | redis | cache | local_?storage | \bserde\b | serializ | \bversion\b
        | \b(add|remove|rename|drop)_(column|index|table|reference)\b
        | \b(app|router|routes?|api|server)\.(get|post|put|patch|delete|route)\b | \.route\(
        | @(Get|Post|Put|Patch|Delete|Request)(Mapping)?\( | ^.\s*resources?\s+:",
    )
    .expect("rollout line pattern")
});

/// Whether anything in a PR's diff can matter while it is rolled out.
#[derive(Debug, Default)]
pub struct RolloutSigns {
    found: bool,
}

impl RolloutSigns {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            found: paths.into_iter().any(|p| ROLLOUT_PATH.is_match(p)),
        }
    }

    /// A removed line counts as much as an added one: dropping a field or a
    /// setting is what old code trips over.
    pub fn on_patch(&mut self, patch: &str) {
        self.found = self.found
            || patch
                .split('\n')
                .filter(|l| {
                    (l.starts_with('+') && !l.starts_with("+++"))
                        || (l.starts_with('-') && !l.starts_with("---"))
                })
                .any(|l| ROLLOUT_LINE.is_match(l));
    }

    pub fn found(&self) -> bool {
        self.found
    }
}

/// Why the malicious-intent check isn't needed. `outside_author` is true for a
/// PR from a fork, or one whose origin isn't known.
pub fn malice_not_needed(tripped: &Tripped, outside_author: bool) -> Option<&'static str> {
    (tripped.tripwires.is_empty() && !outside_author).then_some(
        "Not needed: nothing in this change sets off Yarvis's fixed rules, and it comes from a \
         branch of the repo itself. Run it again to have an agent look anyway.",
    )
}

pub fn rollout_not_needed(signs: &RolloutSigns) -> Option<&'static str> {
    (!signs.found()).then_some(
        "Not needed: this change touches no migration, stored data, queue, flag, setting or \
         deploy file that Yarvis's fixed rules know. Run it again to have an agent look anyway.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::review_workspaces::tripwires::{Tripwire, TripwireKind};

    fn signs(path: &str, patch: &str) -> bool {
        let mut signs = RolloutSigns::new([path]);
        signs.on_patch(patch);
        signs.found()
    }

    #[test]
    fn a_change_that_can_break_a_deploy_needs_the_rollout_check() {
        for path in [
            "db/migrate/20260101_drop_state.rb",
            "server/migrations/0101_x.sql",
            "app/workflows/refund.py",
            "api/openapi.yaml",
            "helm/values.yaml",
            "src/settings.py",
            "app/models/order.py",
            "src/api/types.rs",
            "config/routes.rb",
        ] {
            assert!(signs(path, ""), "{path}");
        }
        for line in [
            "-    state = Column(String)",
            "-    state = models.CharField(max_length=10)",
            "-  @Column() state: string",
            "+    op.drop_column('orders', 'state')",
            "+    if flags.new_checkout:",
            "+  if (isEnabled('new-checkout')) {",
            "+  const on = useNewCheckoutFlag();",
            "+    RefundJob.perform_later(order.id, reason)",
            "+    RefundJob.perform_in(5, order.id)",
            "+  await producer.send({ topic, messages })",
            "+  await redisClient.set(key, value)",
            "-    timeout = os.environ['TIMEOUT']",
            "-  limit: userSettings.limit,",
            "-  router.get('/orders/:id', show)",
            "-        .route(\"/orders/{id}\", get(show))",
            "-    @GetMapping(\"/orders\")",
            "-  resources :orders",
        ] {
            assert!(signs("src/orders.py", line), "{line}");
        }
    }

    #[test]
    fn a_change_to_plain_code_does_not() {
        let patch = "@@ -1,3 +1,3 @@\n 1 context reads settings\n-2 return a - b\n+2 return a + b";
        assert!(!signs("src/math.ts", patch));
        assert!(!signs("docs/readme.md", "+++ b/config\n+Adds two numbers."));
    }

    #[test]
    fn malice_is_needed_for_a_tripwire_or_an_outside_author() {
        let quiet = Tripped::default();
        assert!(malice_not_needed(&quiet, false).is_some());
        assert_eq!(malice_not_needed(&quiet, true), None);
        let tripped = Tripped {
            tripwires: vec![Tripwire {
                kind: TripwireKind::Build,
                path: "build.rs".into(),
                line: None,
                note: "build script".into(),
            }],
            omitted: 0,
        };
        assert_eq!(malice_not_needed(&tripped, false), None);
    }
}
