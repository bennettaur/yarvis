//! When the rollout or external services check has nothing to look at. Each asks
//! questions most changes can't raise, so fixed rules decide from the diff whether
//! an agent is worth starting. The report says it wasn't needed and why, and
//! running it again starts the agent anyway. The malicious-intent check has no
//! such rules: a backdoor in plain code sets nothing off.

use std::sync::LazyLock;

use regex::Regex;

use super::patch_files::PatchIndexEntry;
use super::verification::ReportSection;
use crate::features::factory::pr_review::{is_archive, is_binary_type, is_lockfile};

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
    fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            found: paths.into_iter().any(|p| ROLLOUT_PATH.is_match(p)),
        }
    }

    /// A removed line counts as much as an added one: dropping a field or a
    /// setting is what old code trips over.
    fn on_patch(&mut self, patch: &str) {
        self.found = self.found
            || patch
                .split('\n')
                // The file's header, whose lines start with + and - too.
                .skip_while(|l| !l.starts_with("@@"))
                .filter(|l| l.starts_with(['+', '-']))
                .any(|l| ROLLOUT_LINE.is_match(l));
    }

    fn found(&self) -> bool {
        self.found
    }
}

fn rollout_not_needed(signs: &RolloutSigns) -> Option<&'static str> {
    (!signs.found()).then_some(
        "Not needed: this change touches no migration, stored data, queue, flag, setting or \
         deploy file that Yarvis's fixed rules know. Run it again to have an agent look anyway.",
    )
}

/// Files that hold a client, a prompt or another service's contract, whatever they contain.
static SERVICE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (^|/)(clients|integrations?|connectors?|gateways?|webhooks?|sdks?|llms?|ai|openai|anthropic)/
        | (client|gateway|webhooks?|sdk|llm|api)s?\.\w+$
        | \.(graphqls?|gql|proto|wsdl)$
        | (^|/)(openapi|swagger)[^/]*$",
    )
    .expect("service path pattern")
});

/// Text a model is given, which is often a Markdown file.
static PROMPT_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (^|/)(prompts?|agents?|skills?)/
        | prompts?\.\w+$
        | prompt[^/]*\.(md|markdown|txt|ya?ml|j2|jinja2?)$
        | (^|/)(\.claude|claude-plugins|commands|routines|llms?|ai)/(.*/)?[^/]+\.(md|markdown)$
        | (^|/)(AGENTS|CLAUDE|GEMINI|SKILL|copilot-instructions)(\.local)?\.md$
        | \.mdc$
        | (^|/)\.(cursor|windsurf|cline)rules$
        | (^|/)\.(cursor|codex|clinerules)/",
    )
    .expect("prompt path pattern")
});

/// Pages written for people even in a folder of prompts, in any language.
static READ_ME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(^|/)(README|CHANGELOG)([._-][a-z]{2}([_-][a-z]{2,4})?)?\.(md|markdown|rst|adoc)$",
    )
    .expect("read me pattern")
});

/// Pages written for people anywhere but in a folder of prompts, where
/// `support.md` can be a command.
static NAMED_DOC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (^|/)(CHANGES|HISTORY|CONTRIBUTING|LICEN[CS]E|NOTICE|AUTHORS|CODE_OF_CONDUCT|SECURITY|SUPPORT|ROADMAP)([._-][a-z]{2}([_-][a-z]{2,4})?)?\.(md|markdown)$
        | \.(rst|adoc)$",
    )
    .expect("named doc pattern")
});

/// Markdown in a docs folder, which is skipped unless its path looks like a prompt.
/// Markdown anywhere else can be text a model reads, so it is scanned like code.
static DOCS_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|/)(docs?|documentation)/.*\.(md|markdown)$").expect("docs folder pattern")
});

/// Lines that call another service or a model, or decide what happens when it fails.
static SERVICE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        # HTTP clients.
        \bfetch\w*\( | axios | \bgot(\.\w+)?\( | \bky(\.\w+)?\( | undici | superagent
        | XMLHttpRequest | \bxhr\b | \$\.(ajax|get|post|getJSON)\b | session\.(get|post|put|patch|delete|head|request|send)\(
        | EventSource | web_?socket | sendBeacon
        | \brequests\. | \bhttpx\b | aiohttp | urllib | urlopen | \bimport\s+requests\b
        | Net::HTTP | Faraday | HTTParty | RestClient | Typhoeus | \bExcon\b | \bURI\.open
        | (\b|_)https?\.(get|post|put|patch|delete|head|request|newrequest|send|do|client|defaultclient)\w*
        | \bhttp::\w+\( | http_?request | (?-i:\.Do\(\w*[rR]eq) | (?-i:\bReq\.\w+!?\()
        | \.(get|post|put|patch|delete|send)\w*async\( | file_get_contents
        | ok_?http | http_?client | http_?url_?connection | rest_?template | web_?client | retrofit | feign
        | reqwest | \bureq\b | \bhyper(_util)?:: | octocrab
        | URLSession | URLRequest | Alamofire | \bAF\.request
        | guzzle | \bcurl(_|\b) | \bwget\b | \bgh\s+api\b | RestSharp | HTTPoison | \bdio\.
        | \buse(Query|Mutation|SWR\w*)\b
        # A client this list can't name.
        | \brest\.\w+\.\w+\(
        | client(::new|\(|\.|\)|\s*[:=]) | _client\b | \bsdk\b | [-_/]sdk\b
        | \bapi\w*\.\w+\( | \bapi_?(key|token|client|url|base|host|version)\b
        | base_?url | endpoint | webhook | graphql | \bgql\b | \bt?rpc | grpc | tonic:: | \w+Stub\b
        | json-?rpc | \bsoap | wsdl
        # Named services.
        | stripe | twilio | sendgrid | mailgun | postmark | slack | octokit | shopify | plaid | algolia
        | \bnotion\b | \bjira | hubspot | salesforce | zendesk | airtable | discord | telegram | \bbot\.\w+\(
        | (\b|_)s3\w*\.\w+\( | (put|get|update|delete|query|scan|batch_\w+)_item\( | \bnew\s+\w+Command\(
        | boto3? | botocore | aws[-_.]?sdk | \baws_\w+:: | googleapis | google[-_.]cloud | firebase | supabase | \bazure
        | kafka | \b(sqs|sns)\b | pub_?sub | rabbit_?mq | \bamqp | publish
        | smtp | nodemailer | send_?message\w*\( | send_?e?mail | deliver_(now|later)
        # What happens when a call fails, waits or is refused.
        | \btime_?out | _time_?out | (connect|read|write|request|response|fetch|http|call|socket|idle|max|total|default)timeout
        | abort_?(controller|signal) | \bdeadline
        | retr(y|ies) | max_?(attempts?|tries) | back_?off | jitter | tenacity | circuit_?breaker | idempoten
        | rate_?-?limit | too_?many_?requests | \bthrottl
        | status_?code | raise_for_status | \bres(p|ponse)?\.(ok|status|json|text|body|data|headers)\b
        | \b(401|429|502|503|504)\b
        | oauth | (access|refresh|bearer)_?token | \bbearer\b | \bauthorization\b
        # Models.
        | openai | anthropic | \bclaude | gemini | \bgpt | bedrock | vertex_?ai | mistral | cohere | ollama
        | groq | deepseek | open_?router | hugging_?face | lang_?(chain|graph) | llama | litellm | crewai
        | autogen | \bdspy | pydantic_?ai | \bllms?\b | llm_ | _llm | (?-i:[a-z]LLM)
        | (model|agent|chain|graph|crew)\.a?(invoke|run|stream|batch|generate|predict|kickoff)\w*\(
        | \bmessages\.(create|stream)\( | (generate|stream)_?(text|object|content) | prompt | completions?\b | embeddings?\b
        | max_?(output_?|completion_?)?tokens | \btemperature\b | tool_?(choice|use|calls?)\b
        | (stop|finish)_?reason | response_?format | cache_?control | context_?window
        | tokeni[sz]er | tiktoken | count_?tokens | max_?(turns|steps|iterations)"#,
    )
    .expect("service line pattern")
});

static URL_HOST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\b(?:https?|wss?)://([^/\s"'`)]+)"#).expect("url pattern"));

/// Names an XML format rather than an address, as every inline SVG does.
const XML_NAMESPACE_HOST: &str = "www.w3.org";

fn is_service_line(line: &str) -> bool {
    SERVICE_LINE.is_match(line)
        || URL_HOST
            .captures_iter(line)
            .any(|c| &c[1] != XML_NAMESPACE_HOST)
}

fn is_prompt(path: &str) -> bool {
    PROMPT_PATH.is_match(path) && !READ_ME.is_match(path)
}

/// Whether a file runs nothing and no model reads it: a doc page, or a lockfile
/// full of download links.
fn calls_nothing(path: &str) -> bool {
    let doc = [&READ_ME, &NAMED_DOC, &DOCS_FOLDER]
        .iter()
        .any(|p| p.is_match(path));
    (doc && !is_prompt(path)) || is_lockfile(path)
}

/// Whether anything in a PR's diff calls another service or a model.
#[derive(Debug, Default)]
pub struct ServiceSigns {
    found: bool,
}

impl ServiceSigns {
    fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let by_path = |p: &str| is_prompt(p) || (SERVICE_PATH.is_match(p) && !calls_nothing(p));
        Self {
            found: paths.into_iter().any(by_path),
        }
    }

    /// Unchanged lines count too: a change beside a call often changes what is
    /// done with its answer, and names no service itself.
    fn on_patch(&mut self, path: &str, patch: &str) {
        self.found = self.found
            || (!calls_nothing(path)
                && patch
                    .split('\n')
                    .skip_while(|l| !l.starts_with("@@"))
                    .any(is_service_line));
    }

    fn found(&self) -> bool {
        self.found
    }
}

/// `outside_author` is true for a PR from a fork, or one whose origin isn't known.
/// Someone outside the project is likelier to call a service in a way these rules
/// don't know. The rollout check ignores it on purpose: a migration or a setting
/// looks the same whoever writes it.
fn services_not_needed(signs: &ServiceSigns, outside_author: bool) -> Option<&'static str> {
    (!signs.found() && !outside_author).then_some(
        "Not needed: this change has no call to another service or a model that Yarvis's fixed \
         rules know. Run it again to have an agent look anyway.",
    )
}

/// Whether the rules saw the whole diff. They can't rule anything out from a
/// patch that was cut off, too large or too slow to read, or from a source file git
/// calls binary because it holds a NUL byte, or from an archive, which can hold code.
/// An image, a font, a sound or a video holds nothing they look for.
pub fn all_read(index: &[PatchIndexEntry]) -> bool {
    let harmless = |path: &str| {
        let lower = path.to_lowercase();
        is_binary_type(&lower) && !is_archive(&lower)
    };
    !index.iter().any(|e| {
        let harmless_binary =
            e.binary && harmless(&e.path) && e.old_path.as_deref().is_none_or(harmless);
        e.hides_changes() && !harmless_binary
    })
}

/// What the rules found for a check that may not need an agent.
#[derive(Debug)]
pub enum SectionSigns {
    Rollout(RolloutSigns),
    ExternalServices(ServiceSigns),
}

impl SectionSigns {
    /// `None` for a check that always starts its agent.
    pub fn for_section<'a>(
        section: ReportSection,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Option<Self> {
        match section {
            ReportSection::Rollout => Some(Self::Rollout(RolloutSigns::new(paths))),
            ReportSection::ExternalServices => {
                Some(Self::ExternalServices(ServiceSigns::new(paths)))
            }
            _ => None,
        }
    }

    pub fn on_patch(&mut self, path: &str, patch: &str) {
        match self {
            Self::Rollout(signs) => signs.on_patch(patch),
            Self::ExternalServices(signs) => signs.on_patch(path, patch),
        }
    }

    /// Why no agent is needed, when the rules found nothing for one to judge.
    pub fn not_needed(&self, outside_author: bool) -> Option<&'static str> {
        match self {
            Self::Rollout(signs) => rollout_not_needed(signs),
            Self::ExternalServices(signs) => services_not_needed(signs, outside_author),
        }
    }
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

    fn service_signs(path: &str, lines: &str) -> bool {
        let mut signs = ServiceSigns::new([path]);
        signs.on_patch(path, &format!("--- a/x\n+++ b/x\n@@ -1 +1 @@\n{lines}"));
        signs.found()
    }

    #[test]
    fn a_change_that_calls_a_service_needs_the_external_services_check() {
        for (path, line) in [
            // HTTP clients.
            (
                "src/orders.ts",
                "+  const res = await fetch(`/orders/${id}`);",
            ),
            ("src/orders.ts", "+  const { data } = await axios.get(url);"),
            (
                "src/Orders.tsx",
                "+  const orders = useQuery({ queryKey, queryFn });",
            ),
            ("app/orders.py", "+    r = requests.get(url, params=params)"),
            ("app/orders.py", "+    async with httpx.AsyncClient() as c:"),
            ("app/orders.rb", "+    Net::HTTP.get_response(uri)"),
            ("app/orders.rb", "+    conn = Faraday.new(url: host)"),
            ("orders/load.go", "+\tresp, err := http.Get(u)"),
            (
                "orders/load.go",
                "+\treq, err := http.NewRequestWithContext(ctx, method, u, nil)",
            ),
            ("src/orders.rs", "+    let r = reqwest::get(url).await?;"),
            (
                "src/Orders.java",
                "+    HttpResponse<String> r = httpClient.send(req, handler);",
            ),
            (
                "src/Orders.kt",
                "+    OkHttpClient().newCall(req).execute()",
            ),
            (
                "Sources/Orders.swift",
                "+    let (data, _) = try await URLSession.shared.data(from: url)",
            ),
            ("src/Orders.php", "+    $ch = curl_init($url);"),
            ("scripts/orders.sh", "+curl -fsS \"$HOST/orders\""),
            // SDKs and other ways out.
            ("src/pay.ts", "+  await stripe.charges.create({ amount });"),
            ("app/store.py", "+    s3 = boto3.resource('s3')"),
            (
                "src/store.ts",
                "+import { S3Client } from '@aws-sdk/client-s3';",
            ),
            (
                "src/risk.ts",
                "+  const score = await acmeClient.score(user);",
            ),
            ("orders/load.go", "+\tpb.NewOrdersClient(conn)"),
            (
                "app/notify.rb",
                "+    ReceiptMailer.with(order:).deliver_later",
            ),
            ("app/notify.py", "+    producer.publish(topic, body)"),
            ("package.json", "+    \"@acme/billing-sdk\": \"^2.1.0\","),
            ("src/links.ts", "+const HOST = 'https://files.example.com';"),
            // Models.
            (
                "app/triage.py",
                "+    msg = anthropic.Anthropic().messages.create(model=model)",
            ),
            (
                "src/triage.ts",
                "+  const { object } = await generateObject({ model, schema });",
            ),
            ("src/triage.rb", "+  chat(model: 'gpt-5', messages: msgs)"),
            ("src/triage.go", "+\tMaxTokens: 1024,"),
            (
                "src/triage.rs",
                "+    if answer.stop_reason == StopReason::MaxTokens {",
            ),
            ("src/triage.py", "+    chain = summarize | ChatLLM()"),
            // How a failed call is handled, with the call elsewhere.
            ("src/orders.ts", "-  timeout: 5_000,"),
            ("src/orders.ts", "+  if (!res.ok) return [];"),
            ("app/orders.py", "+@retry(stop=stop_after_attempt(3))"),
            ("app/orders.py", "+    if e.status_code == 404:"),
            ("orders/load.go", "+\tcase 429:"),
            (
                "src/Orders.java",
                "+    builder.connectTimeout(Duration.ofSeconds(2));",
            ),
            ("app/orders.py", "+MAX_ATTEMPTS = 10"),
            // Calls whose import, with the library's name, is outside the hunk.
            ("app/orders.py", "+    self.session.post(url, json=body)"),
            ("app/orders.py", "+    r = session.get(url)"),
            ("src/orders.js", "+  $.ajax({ url, success: show });"),
            ("src/orders.js", "+  xhr.open('GET', url);"),
            (
                "src/Orders.java",
                "+    var r = HttpRequest.newBuilder(uri).build();",
            ),
            ("src/Orders.php", "+    $body = file_get_contents($url);"),
            ("src/Orders.php", "+    $r = Http::post($url, $body);"),
            ("orders/load.go", "+\tresp, err := http.Do(req)"),
            ("src/Orders.cs", "+    var r = await _http.GetAsync(url);"),
            ("lib/orders.ex", "+    body = Req.get!(url).body"),
            (
                "app/store.py",
                "+    s3.put_object(Bucket=b, Key=k, Body=data)",
            ),
            ("app/store.py", "+    s3.upload_fileobj(f, b, k)"),
            ("src/store.js", "+  await s3.putObject(params).promise();"),
            (
                "src/store.ts",
                "+  await c.send(new PutObjectCommand(params));",
            ),
            ("app/store.py", "+    table.put_item(Item=order)"),
            (
                "src/prs.ts",
                "+  const pr = await github.rest.pulls.get(args);",
            ),
            ("src/notes.ts", "+  await notion.pages.create(page);"),
            (
                "src/issues.ts",
                "+  const issue = await jira.getIssue(key);",
            ),
            ("src/notify.js", "+  bot.sendMessage(chatId, text);"),
            ("app/triage.py", "+    r = model.generate_content(parts)"),
            (
                "src/triage.ts",
                "+  const m = await ai.messages.create(params);",
            ),
            ("app/triage.py", "+    out = model.invoke(question)"),
            ("app/triage.py", "+    out = agent.run(question)"),
            // Markdown that isn't clearly a doc can be text a model reads.
            (
                "src/features/triage.md",
                "+Use the search tool_calls first.",
            ),
            // The call is on an unchanged line beside the change.
            (
                "src/orders.ts",
                " const res = await fetch(url);\n-return rows;\n+return [];",
            ),
        ] {
            assert!(service_signs(path, line), "{path}: {line}");
        }
        for path in [
            "src/clients/orders.ts",
            "src/OrdersClient.java",
            "app/integrations/crm.py",
            "lib/webhooks/order.rb",
            "proto/orders.proto",
            "src/llm/summary.ts",
            "src/prompts/summary.md",
            "agents/reviewer.md",
            "app/summary_prompt.txt",
            "app/system_prompt_v2.md",
            "src/heads_down/routines/review-prep.md",
            "claude-plugins/review/shared/findings.md",
            ".claude/commands/ship.md",
            "AGENTS.md",
            "apps/web/CLAUDE.md",
            "src/llm/triage.md",
            "src/ai/rules.md",
            "docs/prompts/triage.md",
            "agents/security-reviewer.md",
            ".claude/commands/support.md",
            "prompts/history-summary.md",
            ".windsurfrules",
            ".clinerules",
            ".clinerules/style.txt",
            ".cursor/rules/api.txt",
            ".codex/config.toml",
        ] {
            assert!(service_signs(path, "+x"), "{path}");
        }
    }

    #[test]
    fn a_change_that_calls_nothing_does_not_need_it() {
        for (path, lines) in [
            (
                "src/math.ts",
                "-export const sum = (a, b) => a - b;\n+export const sum = (a, b) => a + b;",
            ),
            (
                "src/Badge.tsx",
                "+  <span className=\"rounded px-2\">{label}</span>",
            ),
            (
                "src/Icon.tsx",
                "+  <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 8 8\">",
            ),
            (
                "src/Search.tsx",
                "+    const t = setTimeout(() => setShown(true), 150);\n+    return () => clearTimeout(t);",
            ),
            ("src/rows.ts", "+  const rows = fillMissing(days);"),
            ("src/app.css", "+.badge { color: var(--accent); }"),
            (
                "app/price.py",
                "+    total = sum(i.price * i.count for i in items)",
            ),
            (
                "app/models/order.rb",
                "+  validates :total, numericality: true",
            ),
            (
                "db/migrate/1_add_note.sql",
                "+ALTER TABLE orders ADD COLUMN note text;",
            ),
            (
                "src/parse.rs",
                "+    let (head, rest) = line.split_once(':')?;",
            ),
            (
                "orders/sort.go",
                "+\tsort.Slice(orders, func(i, j int) bool { return less(i, j) })",
            ),
            ("src/totals.ts", "+  const n = counts.get(key) ?? 0;"),
            ("app/models/cart.py", "+    self.items.append(item)"),
            // Docs and lockfiles link to services without calling them.
            (
                "README.md",
                "+Set the API key, then call https://api.example.com.",
            ),
            ("README.zh-CN.md", "+See https://api.example.com."),
            ("SECURITY.md", "+Mail security@example.com about a webhook."),
            (
                "uv.lock",
                "+    { url = \"https://files.pythonhosted.org/x.whl\" },",
            ),
            ("src/agents/README.md", "+Each agent calls Claude."),
            ("prompts/README.fr.md", "+Chaque prompt appelle Claude."),
            ("packages/ai/CHANGELOG.md", "+- Retry a timeout."),
            ("src/features/notes.md", "+Totals are rounded up."),
            (
                "docs/setup.md",
                "+See https://stripe.com/docs for the webhook.",
            ),
            (
                "docs/integrations/slack.md",
                "+Open Slack and copy the API key.",
            ),
            (
                "package-lock.json",
                "+      \"resolved\": \"https://registry.npmjs.org/axios/-/axios-1.7.0.tgz\",",
            ),
        ] {
            assert!(!service_signs(path, lines), "{path}: {lines}");
        }
        // The header isn't part of the change.
        let mut signs = ServiceSigns::new(["src/a.ts"]);
        signs.on_patch("src/a.ts", "+++ b/fetch(\n@@ -1 +1 @@\n+a");
        assert!(!signs.found());
    }

    #[test]
    fn an_outside_author_always_gets_the_external_services_agent() {
        let quiet = ServiceSigns::default();
        assert!(services_not_needed(&quiet, false).is_some());
        assert_eq!(services_not_needed(&quiet, true), None);
        let found = ServiceSigns { found: true };
        assert_eq!(services_not_needed(&found, false), None);
    }

    #[test]
    fn a_diff_with_an_unread_patch_rules_nothing_out() {
        let entry = |path: &str, truncated: bool, no_patch: Option<&str>| PatchIndexEntry {
            path: path.into(),
            old_path: None,
            status: "modified".into(),
            additions: 1,
            deletions: 0,
            binary: no_patch == Some("binary"),
            patch_file: None,
            lines: 0,
            bytes: 0,
            truncated,
            no_patch: no_patch.map(Into::into),
            hunks: Vec::new(),
            skim: None,
            marked_by_pr: false,
            long_lines: 0,
        };
        let read = entry("src/a.ts", false, None);
        let slow = Some("the diff took too long to read");
        let image = entry("docs/Shot.PNG", false, Some("binary"));
        assert!(all_read(&[read.clone(), image.clone()]));
        assert!(!all_read(&[read.clone(), entry("src/b.ts", true, None)]));
        assert!(!all_read(&[read.clone(), entry("src/b.ts", false, slow)]));
        // Git calls a source file binary when it holds a NUL byte.
        assert!(!all_read(&[read, entry("src/b.ts", false, Some("binary"))]));
        let archive = entry("assets/lib.zip", false, Some("binary"));
        assert!(!all_read(&[archive]));
        let was_code = PatchIndexEntry {
            old_path: Some("src/b.ts".into()),
            ..image
        };
        assert!(!all_read(&[was_code]));
    }

    #[test]
    fn only_the_rollout_and_external_services_checks_can_be_not_needed() {
        use crate::features::review_workspaces::verification::REPORT_SECTIONS;
        let gated: Vec<ReportSection> = REPORT_SECTIONS
            .into_iter()
            .filter(|s| SectionSigns::for_section(*s, []).is_some())
            .collect();
        assert_eq!(
            gated,
            [ReportSection::Rollout, ReportSection::ExternalServices]
        );
    }
}
