//! When the rollout check has nothing to look at. It asks questions most changes
//! can't raise, so fixed rules decide from the diff whether an agent is worth
//! starting. The report says it wasn't needed and why, and running it again
//! starts the agent anyway. The malicious-intent check has no such rules: a
//! backdoor in plain code sets nothing off.

use std::sync::LazyLock;

use regex::Regex;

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
        r#"(?ix)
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
        | \bjson:" | @JsonProperty | @SerializedName | \bBaseModel\b | \bCodable\b | \bCodingKeys\b
        # A field taken out of a type, which another process may still send or read.
        | ^-\s*(readonly\s+)?\w+\??:\s*[^=(){}]+;\s*$
        | @(Get|Post|Put|Patch|Delete|Request)(Mapping)?\( | ^.\s*resources?\s+:"#,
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
                // The file's header, whose lines start with + and - too.
                .skip_while(|l| !l.starts_with("@@"))
                .filter(|l| l.starts_with(['+', '-']))
                .any(|l| ROLLOUT_LINE.is_match(l));
    }

    pub fn found(&self) -> bool {
        self.found
    }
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
            "-  State string `json:\"state\"`",
            "-  readonly state?: string;",
            "+++queue.size;",
            "--- the old settings",
        ] {
            let patch = format!("--- a/x\n+++ b/x\n@@ -1 +1 @@\n{line}");
            assert!(signs("src/orders.py", &patch), "{line}");
        }
    }

    #[test]
    fn a_change_to_plain_code_does_not() {
        let patch = "@@ -1,3 +1,3 @@\n 1 context reads settings\n-2 return a - b\n+2 return a + b";
        assert!(!signs("src/math.ts", patch));
        assert!(!signs(
            "docs/readme.md",
            "+++ b/config\n@@ -0,0 +1 @@\n+Adds two numbers."
        ));
    }
}
