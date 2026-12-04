
CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;

CREATE TYPE agent_question_status AS ENUM (
    'pending',
    'answered',
    'declined'
);

CREATE TYPE agent_todo_status AS ENUM (
    'pending',
    'in_progress',
    'blocked',
    'done',
    'wont_do'
);

CREATE TYPE alarm_source AS ENUM (
    'app',
    'chat',
    'heads-down'
);

CREATE TYPE alarm_status AS ENUM (
    'scheduled',
    'fired',
    'acknowledged',
    'cancelled'
);

CREATE TYPE artifact_format AS ENUM (
    'markdown',
    'excalidraw'
);

CREATE TYPE artifact_writer AS ENUM (
    'chat',
    'heads-down',
    'specialist'
);

CREATE TYPE attention_category AS ENUM (
    'review',
    'build',
    'slack',
    'general'
);

CREATE TYPE attention_kind AS ENUM (
    'permission',
    'idle',
    'completed',
    'error',
    'info',
    'question',
    'action',
    'message'
);

CREATE TYPE attention_source AS ENUM (
    'claude-hook',
    'chat-agent',
    'system'
);

CREATE TYPE attention_status AS ENUM (
    'pending',
    'read',
    'resolved',
    'dismissed'
);

CREATE TYPE check_rollup AS ENUM (
    'success',
    'failure',
    'pending',
    'none'
);

CREATE TYPE heads_down_answerer AS ENUM (
    'user',
    'decision-model'
);

CREATE TYPE heads_down_question_kind AS ENUM (
    'question',
    'approval'
);

CREATE TYPE heads_down_question_status AS ENUM (
    'open',
    'answered',
    'dismissed'
);

CREATE TYPE heads_down_run_status AS ENUM (
    'active',
    'stopped'
);

CREATE TYPE issue_local_status AS ENUM (
    'todo',
    'in_progress',
    'done'
);

CREATE TYPE message_role AS ENUM (
    'user',
    'assistant',
    'system',
    'tool'
);

CREATE TYPE project_item_kind AS ENUM (
    'jira',
    'github',
    'pr',
    'note'
);

CREATE TYPE project_item_priority AS ENUM (
    'urgent',
    'high',
    'medium',
    'low'
);

CREATE TYPE project_status AS ENUM (
    'active',
    'paused',
    'shipped',
    'abandoned'
);

CREATE TYPE task_scope AS ENUM (
    'daily',
    'weekly'
);

CREATE TYPE task_status AS ENUM (
    'open',
    'done'
);

CREATE TYPE tool_approval AS ENUM (
    'ask',
    'auto'
);

CREATE TYPE tool_policy AS ENUM (
    'always',
    'search',
    'disabled'
);

CREATE TYPE tool_source AS ENUM (
    'builtin',
    'mcp'
);

CREATE TYPE work_stream_kind AS ENUM (
    'work',
    'watch'
);

CREATE TYPE work_stream_link_kind AS ENUM (
    'ticket',
    'workspace',
    'pr',
    'message',
    'review-request'
);

CREATE TYPE work_stream_link_source AS ENUM (
    'chat',
    'heads-down'
);

CREATE TYPE work_stream_status AS ENUM (
    'active',
    'waiting-on-user',
    'waiting-on-others',
    'done',
    'dropped'
);

CREATE TYPE workspace_repo_status AS ENUM (
    'pending',
    'provisioning',
    'ready',
    'removed',
    'error'
);

CREATE TYPE workspace_status AS ENUM (
    'creating',
    'active',
    'archiving',
    'archived',
    'error'
);

CREATE TABLE agent_questions (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    session_key text,
    workspace_id uuid,
    context jsonb NOT NULL,
    questions jsonb NOT NULL,
    status agent_question_status DEFAULT 'pending'::agent_question_status NOT NULL,
    answers jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    answered_at timestamp with time zone
);

CREATE TABLE agent_runs (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    kind text NOT NULL,
    target_key text NOT NULL,
    status text NOT NULL,
    instance text NOT NULL,
    pid integer,
    pid_started_at text,
    result jsonb,
    error text,
    cost_usd double precision,
    session_id text,
    meta jsonb DEFAULT '{}'::jsonb NOT NULL,
    events jsonb DEFAULT '[]'::jsonb NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone,
    processes jsonb DEFAULT '[]'::jsonb NOT NULL
);

CREATE TABLE agent_todos (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    title text NOT NULL,
    details text,
    status agent_todo_status DEFAULT 'pending'::agent_todo_status NOT NULL,
    priority project_item_priority DEFAULT 'medium'::project_item_priority NOT NULL,
    project_id uuid,
    due_at timestamp with time zone,
    notes jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    closed_at timestamp with time zone
);

CREATE TABLE agent_tools (
    id text NOT NULL,
    source tool_source NOT NULL,
    server_id uuid,
    name text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    input_schema jsonb,
    policy tool_policy DEFAULT 'search'::tool_policy NOT NULL,
    content_hash text NOT NULL,
    embedding vector(1536),
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    approval tool_approval DEFAULT 'ask'::tool_approval NOT NULL,
    unattended boolean DEFAULT false NOT NULL
);

CREATE TABLE alarms (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    label text NOT NULL,
    fire_at timestamp with time zone NOT NULL,
    sound boolean DEFAULT true NOT NULL,
    meet_link text,
    status alarm_status DEFAULT 'scheduled'::alarm_status NOT NULL,
    source alarm_source DEFAULT 'app'::alarm_source NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE artifacts (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    title text NOT NULL,
    format artifact_format DEFAULT 'markdown'::artifact_format NOT NULL,
    content text DEFAULT ''::text NOT NULL,
    created_by artifact_writer DEFAULT 'chat'::artifact_writer NOT NULL,
    untrusted boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE attention_items (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    seq bigint NOT NULL,
    source attention_source NOT NULL,
    session_key text,
    workspace_id uuid,
    kind attention_kind NOT NULL,
    title text NOT NULL,
    body text,
    status attention_status DEFAULT 'pending'::attention_status NOT NULL,
    nav_target jsonb,
    payload jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    read_at timestamp with time zone,
    resolved_at timestamp with time zone,
    category attention_category DEFAULT 'general'::attention_category NOT NULL,
    risk text
);

CREATE SEQUENCE attention_items_seq_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE attention_items_seq_seq OWNED BY attention_items.seq;

CREATE TABLE azure_devops_filters (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    scope text NOT NULL,
    project text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE azure_devops_stars (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    org text NOT NULL,
    project text NOT NULL,
    repo text NOT NULL,
    pr_id integer NOT NULL,
    title text,
    url text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE cc_session_digests (
    session_id text NOT NULL,
    project_dir text NOT NULL,
    source_mtime_ms bigint NOT NULL,
    memory_id uuid,
    entry_count integer DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE chat_messages (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    session_id uuid NOT NULL,
    role message_role NOT NULL,
    content text NOT NULL,
    tool_calls jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    metadata jsonb
);

CREATE TABLE chat_scheduled_tasks (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    session_id uuid NOT NULL,
    title text NOT NULL,
    prompt text NOT NULL,
    origin text DEFAULT 'chat'::text NOT NULL,
    provider text,
    model text,
    attempt integer DEFAULT 1 NOT NULL,
    parent_id uuid,
    due_at timestamp with time zone NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    fired_at timestamp with time zone,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    wakes_pass boolean DEFAULT false NOT NULL
);

CREATE TABLE chat_sessions (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    title text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    hidden boolean DEFAULT false NOT NULL
);

CREATE TABLE clipboard_entries (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    label text NOT NULL,
    content text NOT NULL,
    tags jsonb DEFAULT '[]'::jsonb NOT NULL,
    pinned boolean DEFAULT false NOT NULL,
    use_count integer DEFAULT 0 NOT NULL,
    last_used_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE custom_providers (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    base_url text NOT NULL,
    api_kind text NOT NULL,
    models jsonb DEFAULT '[]'::jsonb NOT NULL,
    header_names jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE embeddings_config (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    base_url text NOT NULL,
    model text NOT NULL,
    api_kind text DEFAULT 'openai'::text NOT NULL,
    dimensions integer NOT NULL,
    header_names jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE events (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    type text NOT NULL,
    source text,
    payload jsonb,
    occurred_at timestamp with time zone DEFAULT now() NOT NULL,
    processed_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    external_id text
);

CREATE TABLE github_filters (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    query text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE github_pr_config (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    review_query text NOT NULL,
    reviewing_lookback_days integer NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE github_stars (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    owner text NOT NULL,
    repo text NOT NULL,
    number integer NOT NULL,
    title text,
    url text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE google_tokens (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    access_token text NOT NULL,
    refresh_token text,
    scope text,
    expires_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE heads_down_feedback_handoffs (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    run_id uuid NOT NULL,
    pr_key text NOT NULL,
    workspace_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE heads_down_messages (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    body text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    seen_at timestamp with time zone
);

CREATE TABLE heads_down_passes (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    run_id uuid NOT NULL,
    chat_session_id uuid,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone,
    notes text,
    sleep_minutes integer,
    sleep_reason text,
    error text,
    routines_offered jsonb DEFAULT '[]'::jsonb NOT NULL,
    routines_done jsonb DEFAULT '[]'::jsonb NOT NULL
);

CREATE TABLE heads_down_questions (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    kind heads_down_question_kind NOT NULL,
    stream_id uuid,
    question text NOT NULL,
    situation text,
    options jsonb DEFAULT '[]'::jsonb NOT NULL,
    action text,
    tool_args jsonb,
    args_hash text,
    status heads_down_question_status DEFAULT 'open'::heads_down_question_status NOT NULL,
    choice text,
    answer text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    answered_at timestamp with time zone,
    used_at timestamp with time zone,
    answered_by heads_down_answerer
);

CREATE TABLE heads_down_runs (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    focus text,
    status heads_down_run_status DEFAULT 'active'::heads_down_run_status NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    stopped_at timestamp with time zone,
    paused_at timestamp with time zone,
    stop_at timestamp with time zone
);

CREATE TABLE issue_filters (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    provider text NOT NULL,
    name text NOT NULL,
    query text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE issue_links (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    provider text NOT NULL,
    source_key text NOT NULL,
    external_id text NOT NULL,
    title text,
    url text,
    local_status issue_local_status DEFAULT 'todo'::issue_local_status NOT NULL,
    workspace_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE issue_stars (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    provider text NOT NULL,
    source_key text NOT NULL,
    external_id text NOT NULL,
    title text,
    url text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE job_config (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    cc_digest_enabled boolean DEFAULT false NOT NULL,
    cc_digest_project_dirs jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE job_runs (
    name text NOT NULL,
    last_started_at timestamp with time zone,
    last_finished_at timestamp with time zone,
    last_status text,
    last_error text,
    lease_until timestamp with time zone,
    cursor jsonb,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE mcp_servers (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    transport text NOT NULL,
    url text,
    command text,
    args jsonb DEFAULT '[]'::jsonb NOT NULL,
    header_names jsonb DEFAULT '[]'::jsonb NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    oauth boolean DEFAULT false NOT NULL,
    oauth_scope text
);

CREATE TABLE memories (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    content text NOT NULL,
    metadata jsonb,
    embedding vector(1536),
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    kind text DEFAULT 'fact'::text NOT NULL,
    source_ref jsonb,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    superseded_at timestamp with time zone,
    superseded_by_id uuid,
    valid_from timestamp with time zone DEFAULT now() NOT NULL,
    valid_until timestamp with time zone,
    confirmed_at timestamp with time zone DEFAULT now() NOT NULL,
    confirm_count integer DEFAULT 0 NOT NULL,
    CONSTRAINT memories_valid_range CHECK (((valid_until IS NULL) OR (valid_until >= valid_from)))
);

CREATE TABLE mutation_runs (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_id uuid NOT NULL,
    pr_id uuid NOT NULL,
    ref_key text NOT NULL,
    head_sha text NOT NULL,
    status text DEFAULT 'running'::text NOT NULL,
    phase text DEFAULT 'copying'::text NOT NULL,
    instance text NOT NULL,
    settings jsonb DEFAULT '{}'::jsonb NOT NULL,
    pid integer,
    pid_started_at text,
    plan_run_id uuid,
    explain_run_id uuid,
    plan jsonb,
    execution jsonb,
    summary jsonb,
    findings jsonb,
    error text,
    cost_usd double precision,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone
);

CREATE TABLE omni_layouts (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    spec jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE pr_guides (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    ref_key text NOT NULL,
    provider text NOT NULL,
    title text,
    url text,
    head_sha text NOT NULL,
    steps jsonb NOT NULL,
    current_step integer DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    graph jsonb
);

CREATE TABLE pr_insights (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    ref_key text NOT NULL,
    provider text NOT NULL,
    path text NOT NULL,
    start_line integer NOT NULL,
    end_line integer NOT NULL,
    head_sha text NOT NULL,
    question text NOT NULL,
    answer text NOT NULL,
    posted_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE pr_review_marks (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    ref_key text NOT NULL,
    head_sha text NOT NULL,
    base_sha text,
    merge_base_sha text,
    source text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE pr_update_watches (
    ref_key text NOT NULL,
    seen_head_sha text NOT NULL,
    seen_at timestamp with time zone NOT NULL,
    alerted_head_sha text,
    alerting_at timestamp with time zone,
    alerted_at timestamp with time zone,
    unattended_run_at timestamp with time zone,
    unattended_head_sha text,
    tab_opened_at timestamp with time zone
);

CREATE TABLE project_items (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    project_id uuid NOT NULL,
    kind project_item_kind NOT NULL,
    external_key text,
    title text NOT NULL,
    priority project_item_priority DEFAULT 'medium'::project_item_priority NOT NULL,
    note text,
    done_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE projects (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    status project_status DEFAULT 'active'::project_status NOT NULL,
    summary text,
    focus text,
    repo_ids jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE provider_models (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    provider_id text NOT NULL,
    model_id text NOT NULL,
    capabilities jsonb DEFAULT '[]'::jsonb NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    sort_order integer DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE repos (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    owner text NOT NULL,
    repo text NOT NULL,
    clone_url text NOT NULL,
    default_branch text,
    primary_clone_path text NOT NULL,
    setup_script text,
    run_script text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    pull_issues boolean DEFAULT false NOT NULL,
    tracker jsonb,
    playbooks jsonb DEFAULT '{}'::jsonb NOT NULL,
    verification_checks jsonb
);

CREATE TABLE revert_investigations (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    repo_id uuid NOT NULL,
    original_number integer NOT NULL,
    original_title text NOT NULL,
    original_url text NOT NULL,
    revert_kind text NOT NULL,
    revert_ref text NOT NULL,
    revert_title text NOT NULL,
    revert_url text NOT NULL,
    status text DEFAULT 'detected'::text NOT NULL,
    workspace_id uuid,
    detected_at timestamp with time zone DEFAULT now() NOT NULL,
    started_at timestamp with time zone,
    ready_at timestamp with time zone
);

CREATE TABLE review_drafts (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    ref_key text NOT NULL,
    source text NOT NULL,
    source_key text NOT NULL,
    label text NOT NULL,
    path text NOT NULL,
    line integer NOT NULL,
    head_sha text NOT NULL,
    title text NOT NULL,
    body text NOT NULL,
    edited_body text,
    status text DEFAULT 'open'::text NOT NULL,
    outcome text,
    stale boolean DEFAULT false NOT NULL,
    posted_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE review_preps (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    ref_key text NOT NULL,
    ref jsonb NOT NULL,
    workspace_id uuid,
    pr_id uuid,
    state text DEFAULT 'queued'::text NOT NULL,
    head_sha text,
    verdict text,
    note text,
    attention_key text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    raised_at timestamp with time zone,
    risk text,
    backlogged_at timestamp with time zone,
    requested_at timestamp with time zone
);

CREATE TABLE review_workspace_prs (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_id uuid NOT NULL,
    ref_key text NOT NULL,
    ref jsonb NOT NULL,
    title text DEFAULT ''::text NOT NULL,
    author text,
    head_ref text,
    base_ref text,
    color_index integer NOT NULL,
    "position" integer NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    error text,
    worktree_path text NOT NULL,
    worktree_status text DEFAULT 'pending'::text NOT NULL,
    head_sha text,
    base_sha text,
    merge_base_sha text,
    setup_consent text,
    setup_status text,
    setup_log text,
    added_at timestamp with time zone DEFAULT now() NOT NULL,
    setup_head_sha text
);

CREATE TABLE review_workspaces (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    status text DEFAULT 'active'::text NOT NULL,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    last_opened_at timestamp with time zone,
    ask_claude_repo_config boolean DEFAULT false NOT NULL,
    opened_by text DEFAULT 'user'::text NOT NULL
);

CREATE TABLE scheduled_job_runs (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    job_id uuid NOT NULL,
    trigger text NOT NULL,
    status text NOT NULL,
    output text,
    error text,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone
);

CREATE TABLE scheduled_jobs (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    description text,
    cron text NOT NULL,
    agent_kind text NOT NULL,
    agent_config jsonb DEFAULT '{}'::jsonb NOT NULL,
    prompt text NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE stall_reminders (
    item_key text NOT NULL,
    kind text NOT NULL,
    waiting_since timestamp with time zone NOT NULL,
    count integer DEFAULT 0 NOT NULL,
    last_reminded_at timestamp with time zone,
    stopped_at timestamp with time zone
);

CREATE TABLE suggestion_dismissals (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    ref_key text NOT NULL,
    reason text,
    expires_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE tasks (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    title text NOT NULL,
    status task_status DEFAULT 'open'::task_status NOT NULL,
    scope task_scope NOT NULL,
    target_date date,
    notes text,
    source_session_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    completed_at timestamp with time zone,
    workspace_id uuid,
    project_id uuid
);

CREATE TABLE telegram_chats (
    chat_id bigint NOT NULL,
    active_session_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    provider text,
    model text
);

CREATE TABLE verification_feedback (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    ref_key text NOT NULL,
    run_id uuid NOT NULL,
    head_sha text,
    section text NOT NULL,
    kind text NOT NULL,
    item_key text NOT NULL,
    item jsonb NOT NULL,
    verdict text,
    rating text,
    reason text,
    actions jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE voice_config (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    stt_provider text DEFAULT ''::text NOT NULL,
    stt_model text DEFAULT ''::text NOT NULL,
    stt_language text DEFAULT ''::text NOT NULL,
    tts_provider text DEFAULT ''::text NOT NULL,
    tts_model text DEFAULT ''::text NOT NULL,
    tts_voice text DEFAULT ''::text NOT NULL,
    tts_ref_audio text DEFAULT ''::text NOT NULL,
    tts_extras jsonb DEFAULT '{}'::jsonb NOT NULL,
    speak_replies boolean DEFAULT true NOT NULL,
    hands_free boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE wip_config (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    sources jsonb NOT NULL,
    issue_labels jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE work_stream_links (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    stream_id uuid NOT NULL,
    kind work_stream_link_kind NOT NULL,
    ref_key text NOT NULL,
    ref jsonb NOT NULL,
    title text,
    state text,
    observed_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    created_by work_stream_link_source DEFAULT 'chat'::work_stream_link_source NOT NULL
);

CREATE TABLE work_streams (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    title text NOT NULL,
    summary text,
    status work_stream_status DEFAULT 'active'::work_stream_status NOT NULL,
    priority project_item_priority DEFAULT 'medium'::project_item_priority NOT NULL,
    project_id uuid,
    next_action text,
    waiting_on text,
    wake_at timestamp with time zone,
    notes jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    closed_at timestamp with time zone,
    paused_at timestamp with time zone,
    category attention_category,
    ship jsonb,
    kind work_stream_kind DEFAULT 'work'::work_stream_kind NOT NULL,
    watch_condition text,
    watch_every_minutes integer,
    expires_at timestamp with time zone,
    CONSTRAINT work_streams_watch_fields_check CHECK (((kind = 'watch'::work_stream_kind) = ((watch_condition IS NOT NULL) AND (watch_every_minutes IS NOT NULL) AND (expires_at IS NOT NULL))))
);

CREATE TABLE workspace_agent_sessions (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_id uuid NOT NULL,
    session_key text NOT NULL,
    claude_session_id text NOT NULL,
    pid integer NOT NULL,
    source text,
    end_reason text,
    first_seen_at timestamp with time zone DEFAULT now() NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    ended_at timestamp with time zone,
    harness text
);

CREATE TABLE workspace_extra_worktrees (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_repo_id uuid NOT NULL,
    branch text NOT NULL,
    worktree_path text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE workspace_repo_pr (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_repo_id uuid NOT NULL,
    pr_number integer NOT NULL,
    pr_url text,
    pr_state text,
    is_draft boolean,
    mergeable text,
    check_rollup check_rollup DEFAULT 'none'::check_rollup NOT NULL,
    checks jsonb,
    last_polled_at timestamp with time zone,
    last_error text,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    review_decision text,
    head_sha text,
    head_branch text,
    dismissed boolean DEFAULT false NOT NULL
);

CREATE TABLE workspace_repos (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_id uuid NOT NULL,
    repo_id uuid NOT NULL,
    status workspace_repo_status DEFAULT 'pending'::workspace_repo_status NOT NULL,
    branch text NOT NULL,
    base_branch text NOT NULL,
    worktree_path text NOT NULL,
    setup_log text,
    setup_exit_code integer,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    existing_branch boolean DEFAULT false NOT NULL,
    prs_polled_at timestamp with time zone,
    prs_poll_error text
);

CREATE TABLE workspace_review_comments (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_repo_id uuid NOT NULL,
    path text NOT NULL,
    start_line integer NOT NULL,
    end_line integer NOT NULL,
    commit_sha text,
    body text NOT NULL,
    resolved_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    source text DEFAULT 'user'::text NOT NULL
);

CREATE TABLE workspaces (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    slug text NOT NULL,
    status workspace_status DEFAULT 'creating'::workspace_status NOT NULL,
    root_path text NOT NULL,
    summary text,
    merged_pr_url text,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    archived_at timestamp with time zone,
    pending_issue_prompt text,
    pending_harness text
);

ALTER TABLE ONLY attention_items ALTER COLUMN seq SET DEFAULT nextval('attention_items_seq_seq'::regclass);

ALTER TABLE ONLY agent_questions
    ADD CONSTRAINT agent_questions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY agent_runs
    ADD CONSTRAINT agent_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY agent_todos
    ADD CONSTRAINT agent_todos_pkey PRIMARY KEY (id);

ALTER TABLE ONLY agent_tools
    ADD CONSTRAINT agent_tools_pkey PRIMARY KEY (id);

ALTER TABLE ONLY alarms
    ADD CONSTRAINT alarms_pkey PRIMARY KEY (id);

ALTER TABLE ONLY artifacts
    ADD CONSTRAINT artifacts_pkey PRIMARY KEY (id);

ALTER TABLE ONLY attention_items
    ADD CONSTRAINT attention_items_pkey PRIMARY KEY (id);

ALTER TABLE ONLY azure_devops_filters
    ADD CONSTRAINT azure_devops_filters_pkey PRIMARY KEY (id);

ALTER TABLE ONLY azure_devops_stars
    ADD CONSTRAINT azure_devops_stars_pkey PRIMARY KEY (id);

ALTER TABLE ONLY cc_session_digests
    ADD CONSTRAINT cc_session_digests_pkey PRIMARY KEY (session_id);

ALTER TABLE ONLY chat_messages
    ADD CONSTRAINT chat_messages_pkey PRIMARY KEY (id);

ALTER TABLE ONLY chat_scheduled_tasks
    ADD CONSTRAINT chat_scheduled_tasks_pkey PRIMARY KEY (id);

ALTER TABLE ONLY chat_sessions
    ADD CONSTRAINT chat_sessions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY clipboard_entries
    ADD CONSTRAINT clipboard_entries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY custom_providers
    ADD CONSTRAINT custom_providers_pkey PRIMARY KEY (id);

ALTER TABLE ONLY embeddings_config
    ADD CONSTRAINT embeddings_config_pkey PRIMARY KEY (id);

ALTER TABLE ONLY events
    ADD CONSTRAINT events_pkey PRIMARY KEY (id);

ALTER TABLE ONLY github_filters
    ADD CONSTRAINT github_filters_pkey PRIMARY KEY (id);

ALTER TABLE ONLY github_pr_config
    ADD CONSTRAINT github_pr_config_pkey PRIMARY KEY (id);

ALTER TABLE ONLY github_stars
    ADD CONSTRAINT github_stars_pkey PRIMARY KEY (id);

ALTER TABLE ONLY google_tokens
    ADD CONSTRAINT google_tokens_pkey PRIMARY KEY (id);

ALTER TABLE ONLY heads_down_feedback_handoffs
    ADD CONSTRAINT heads_down_feedback_handoffs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY heads_down_messages
    ADD CONSTRAINT heads_down_messages_pkey PRIMARY KEY (id);

ALTER TABLE ONLY heads_down_passes
    ADD CONSTRAINT heads_down_passes_pkey PRIMARY KEY (id);

ALTER TABLE ONLY heads_down_questions
    ADD CONSTRAINT heads_down_questions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY heads_down_runs
    ADD CONSTRAINT heads_down_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_filters
    ADD CONSTRAINT issue_filters_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_links
    ADD CONSTRAINT issue_links_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_stars
    ADD CONSTRAINT issue_stars_pkey PRIMARY KEY (id);

ALTER TABLE ONLY job_config
    ADD CONSTRAINT job_config_pkey PRIMARY KEY (id);

ALTER TABLE ONLY job_runs
    ADD CONSTRAINT job_runs_pkey PRIMARY KEY (name);

ALTER TABLE ONLY mcp_servers
    ADD CONSTRAINT mcp_servers_pkey PRIMARY KEY (id);

ALTER TABLE ONLY memories
    ADD CONSTRAINT memories_pkey PRIMARY KEY (id);

ALTER TABLE ONLY mutation_runs
    ADD CONSTRAINT mutation_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY omni_layouts
    ADD CONSTRAINT omni_layouts_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_guides
    ADD CONSTRAINT pr_guides_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_insights
    ADD CONSTRAINT pr_insights_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_review_marks
    ADD CONSTRAINT pr_review_marks_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_update_watches
    ADD CONSTRAINT pr_update_watches_pkey PRIMARY KEY (ref_key);

ALTER TABLE ONLY project_items
    ADD CONSTRAINT project_items_pkey PRIMARY KEY (id);

ALTER TABLE ONLY projects
    ADD CONSTRAINT projects_pkey PRIMARY KEY (id);

ALTER TABLE ONLY provider_models
    ADD CONSTRAINT provider_models_pkey PRIMARY KEY (id);

ALTER TABLE ONLY repos
    ADD CONSTRAINT repos_pkey PRIMARY KEY (id);

ALTER TABLE ONLY revert_investigations
    ADD CONSTRAINT revert_investigations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY review_drafts
    ADD CONSTRAINT review_drafts_pkey PRIMARY KEY (id);

ALTER TABLE ONLY review_preps
    ADD CONSTRAINT review_preps_pkey PRIMARY KEY (id);

ALTER TABLE ONLY review_workspace_prs
    ADD CONSTRAINT review_workspace_prs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY review_workspaces
    ADD CONSTRAINT review_workspaces_pkey PRIMARY KEY (id);

ALTER TABLE ONLY scheduled_job_runs
    ADD CONSTRAINT scheduled_job_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY scheduled_jobs
    ADD CONSTRAINT scheduled_jobs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY stall_reminders
    ADD CONSTRAINT stall_reminders_pkey PRIMARY KEY (item_key);

ALTER TABLE ONLY suggestion_dismissals
    ADD CONSTRAINT suggestion_dismissals_pkey PRIMARY KEY (id);

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_pkey PRIMARY KEY (id);

ALTER TABLE ONLY telegram_chats
    ADD CONSTRAINT telegram_chats_pkey PRIMARY KEY (chat_id);

ALTER TABLE ONLY verification_feedback
    ADD CONSTRAINT verification_feedback_pkey PRIMARY KEY (id);

ALTER TABLE ONLY voice_config
    ADD CONSTRAINT voice_config_pkey PRIMARY KEY (id);

ALTER TABLE ONLY wip_config
    ADD CONSTRAINT wip_config_pkey PRIMARY KEY (id);

ALTER TABLE ONLY work_stream_links
    ADD CONSTRAINT work_stream_links_pkey PRIMARY KEY (id);

ALTER TABLE ONLY work_streams
    ADD CONSTRAINT work_streams_pkey PRIMARY KEY (id);

ALTER TABLE ONLY workspace_agent_sessions
    ADD CONSTRAINT workspace_agent_sessions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY workspace_extra_worktrees
    ADD CONSTRAINT workspace_extra_worktrees_pkey PRIMARY KEY (id);

ALTER TABLE ONLY workspace_repo_pr
    ADD CONSTRAINT workspace_repo_pr_pkey PRIMARY KEY (id);

ALTER TABLE ONLY workspace_repos
    ADD CONSTRAINT workspace_repos_pkey PRIMARY KEY (id);

ALTER TABLE ONLY workspace_review_comments
    ADD CONSTRAINT workspace_review_comments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY workspaces
    ADD CONSTRAINT workspaces_pkey PRIMARY KEY (id);

CREATE INDEX agent_questions_session_status_idx ON agent_questions USING btree (session_key, status);

CREATE INDEX agent_runs_target_idx ON agent_runs USING btree (kind, target_key, started_at DESC NULLS LAST);

CREATE INDEX agent_todos_status_idx ON agent_todos USING btree (status, priority);

CREATE INDEX alarms_status_fire_at_idx ON alarms USING btree (status, fire_at);

CREATE INDEX artifacts_updated_at_idx ON artifacts USING btree (updated_at);

CREATE UNIQUE INDEX attention_pending_dedupe_idx ON attention_items USING btree (session_key, kind) WHERE (status = 'pending'::attention_status);

CREATE INDEX attention_status_seq_idx ON attention_items USING btree (status, seq);

CREATE UNIQUE INDEX azure_devops_stars_pr_idx ON azure_devops_stars USING btree (org, project, repo, pr_id);

CREATE INDEX cc_session_digests_project_idx ON cc_session_digests USING btree (project_dir);

CREATE INDEX chat_scheduled_tasks_due_idx ON chat_scheduled_tasks USING btree (status, due_at);

CREATE INDEX chat_scheduled_tasks_session_idx ON chat_scheduled_tasks USING btree (session_id, status);

CREATE INDEX clipboard_entries_ranking_idx ON clipboard_entries USING btree (pinned, last_used_at);

CREATE UNIQUE INDEX events_external_id_idx ON events USING btree (external_id);

CREATE INDEX events_occurred_idx ON events USING btree (occurred_at);

CREATE INDEX events_processed_occurred_idx ON events USING btree (processed_at, occurred_at);

CREATE INDEX events_type_idx ON events USING btree (type);

CREATE UNIQUE INDEX github_stars_pr_idx ON github_stars USING btree (owner, repo, number);

CREATE UNIQUE INDEX heads_down_feedback_handoffs_run_pr_idx ON heads_down_feedback_handoffs USING btree (run_id, pr_key);

CREATE INDEX heads_down_messages_unseen_idx ON heads_down_messages USING btree (created_at) WHERE (seen_at IS NULL);

CREATE INDEX heads_down_passes_run_idx ON heads_down_passes USING btree (run_id, started_at);

CREATE INDEX heads_down_passes_started_idx ON heads_down_passes USING btree (started_at);

CREATE INDEX heads_down_questions_args_idx ON heads_down_questions USING btree (action, args_hash);

CREATE INDEX heads_down_questions_status_idx ON heads_down_questions USING btree (status, created_at);

CREATE UNIQUE INDEX heads_down_runs_one_active_idx ON heads_down_runs USING btree (status) WHERE (status = 'active'::heads_down_run_status);

CREATE UNIQUE INDEX issue_links_issue_idx ON issue_links USING btree (provider, source_key, external_id);

CREATE UNIQUE INDEX issue_stars_issue_idx ON issue_stars USING btree (provider, source_key, external_id);

CREATE INDEX memories_embedding_hnsw_idx ON memories USING hnsw (embedding vector_cosine_ops) WHERE (superseded_at IS NULL);

CREATE INDEX memories_live_kind_created_idx ON memories USING btree (kind, created_at) WHERE (superseded_at IS NULL);

CREATE INDEX mutation_runs_pr_idx ON mutation_runs USING btree (pr_id, started_at DESC NULLS LAST);

CREATE UNIQUE INDEX pr_guides_ref_idx ON pr_guides USING btree (ref_key);

CREATE INDEX pr_insights_ref_idx ON pr_insights USING btree (ref_key, path);

CREATE UNIQUE INDEX pr_review_marks_provider_idx ON pr_review_marks USING btree (ref_key, head_sha) WHERE (source = 'provider'::text);

CREATE INDEX pr_review_marks_ref_idx ON pr_review_marks USING btree (ref_key, created_at DESC NULLS LAST);

CREATE UNIQUE INDEX project_items_external_unique_idx ON project_items USING btree (project_id, external_key) WHERE (external_key IS NOT NULL);

CREATE INDEX project_items_project_idx ON project_items USING btree (project_id, priority);

CREATE UNIQUE INDEX projects_name_unique_idx ON projects USING btree (lower(name));

CREATE INDEX projects_status_idx ON projects USING btree (status);

CREATE UNIQUE INDEX provider_models_provider_model_idx ON provider_models USING btree (provider_id, model_id);

CREATE UNIQUE INDEX repos_owner_repo_idx ON repos USING btree (owner, repo);

CREATE UNIQUE INDEX revert_investigations_original_idx ON revert_investigations USING btree (repo_id, original_number);

CREATE UNIQUE INDEX review_drafts_source_key_idx ON review_drafts USING btree (ref_key, source, source_key);

CREATE UNIQUE INDEX review_preps_ref_key_idx ON review_preps USING btree (ref_key);

CREATE INDEX review_preps_state_idx ON review_preps USING btree (state);

CREATE INDEX review_preps_workspace_idx ON review_preps USING btree (workspace_id);

CREATE UNIQUE INDEX review_workspace_prs_ws_ref_idx ON review_workspace_prs USING btree (workspace_id, ref_key);

CREATE INDEX scheduled_job_runs_job_idx ON scheduled_job_runs USING btree (job_id, started_at DESC NULLS LAST);

CREATE UNIQUE INDEX scheduled_jobs_name_unique_idx ON scheduled_jobs USING btree (name);

CREATE UNIQUE INDEX suggestion_dismissals_ref_unique_idx ON suggestion_dismissals USING btree (ref_key);

CREATE UNIQUE INDEX verification_feedback_item_idx ON verification_feedback USING btree (ref_key, run_id, section, item_key);

CREATE INDEX verification_feedback_updated_idx ON verification_feedback USING btree (updated_at DESC NULLS LAST);

CREATE INDEX work_stream_links_ref_key_idx ON work_stream_links USING btree (ref_key);

CREATE UNIQUE INDEX work_stream_links_ref_unique_idx ON work_stream_links USING btree (stream_id, ref_key);

CREATE INDEX work_streams_status_idx ON work_streams USING btree (status, priority);

CREATE UNIQUE INDEX workspace_agent_sessions_key_session_idx ON workspace_agent_sessions USING btree (session_key, claude_session_id);

CREATE INDEX workspace_agent_sessions_workspace_idx ON workspace_agent_sessions USING btree (workspace_id);

CREATE UNIQUE INDEX workspace_extra_worktrees_path_idx ON workspace_extra_worktrees USING btree (workspace_repo_id, worktree_path);

CREATE UNIQUE INDEX workspace_repo_pr_wr_number_idx ON workspace_repo_pr USING btree (workspace_repo_id, pr_number);

CREATE UNIQUE INDEX workspace_repos_ws_repo_idx ON workspace_repos USING btree (workspace_id, repo_id);

CREATE INDEX workspace_review_comments_wr_path_idx ON workspace_review_comments USING btree (workspace_repo_id, path);

CREATE UNIQUE INDEX workspaces_slug_active_idx ON workspaces USING btree (slug) WHERE (status <> 'archived'::workspace_status);

ALTER TABLE ONLY agent_questions
    ADD CONSTRAINT agent_questions_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE SET NULL;

ALTER TABLE ONLY agent_todos
    ADD CONSTRAINT agent_todos_project_id_projects_id_fk FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE SET NULL;

ALTER TABLE ONLY attention_items
    ADD CONSTRAINT attention_items_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE SET NULL;

ALTER TABLE ONLY cc_session_digests
    ADD CONSTRAINT cc_session_digests_memory_id_memories_id_fk FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE SET NULL;

ALTER TABLE ONLY chat_messages
    ADD CONSTRAINT chat_messages_session_id_chat_sessions_id_fk FOREIGN KEY (session_id) REFERENCES chat_sessions(id) ON DELETE CASCADE;

ALTER TABLE ONLY chat_scheduled_tasks
    ADD CONSTRAINT chat_scheduled_tasks_session_id_chat_sessions_id_fk FOREIGN KEY (session_id) REFERENCES chat_sessions(id) ON DELETE CASCADE;

ALTER TABLE ONLY heads_down_feedback_handoffs
    ADD CONSTRAINT heads_down_feedback_handoffs_run_id_heads_down_runs_id_fk FOREIGN KEY (run_id) REFERENCES heads_down_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY heads_down_feedback_handoffs
    ADD CONSTRAINT heads_down_feedback_handoffs_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE SET NULL;

ALTER TABLE ONLY heads_down_passes
    ADD CONSTRAINT heads_down_passes_chat_session_id_chat_sessions_id_fk FOREIGN KEY (chat_session_id) REFERENCES chat_sessions(id) ON DELETE SET NULL;

ALTER TABLE ONLY heads_down_passes
    ADD CONSTRAINT heads_down_passes_run_id_heads_down_runs_id_fk FOREIGN KEY (run_id) REFERENCES heads_down_runs(id) ON DELETE CASCADE;

ALTER TABLE ONLY heads_down_questions
    ADD CONSTRAINT heads_down_questions_stream_id_work_streams_id_fk FOREIGN KEY (stream_id) REFERENCES work_streams(id) ON DELETE SET NULL;

ALTER TABLE ONLY issue_links
    ADD CONSTRAINT issue_links_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE SET NULL;

ALTER TABLE ONLY mutation_runs
    ADD CONSTRAINT mutation_runs_pr_id_review_workspace_prs_id_fk FOREIGN KEY (pr_id) REFERENCES review_workspace_prs(id) ON DELETE CASCADE;

ALTER TABLE ONLY mutation_runs
    ADD CONSTRAINT mutation_runs_workspace_id_review_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES review_workspaces(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_items
    ADD CONSTRAINT project_items_project_id_projects_id_fk FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY revert_investigations
    ADD CONSTRAINT revert_investigations_repo_id_repos_id_fk FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY revert_investigations
    ADD CONSTRAINT revert_investigations_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE SET NULL;

ALTER TABLE ONLY review_preps
    ADD CONSTRAINT review_preps_pr_id_review_workspace_prs_id_fk FOREIGN KEY (pr_id) REFERENCES review_workspace_prs(id) ON DELETE SET NULL;

ALTER TABLE ONLY review_preps
    ADD CONSTRAINT review_preps_workspace_id_review_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES review_workspaces(id) ON DELETE SET NULL;

ALTER TABLE ONLY review_workspace_prs
    ADD CONSTRAINT review_workspace_prs_workspace_id_review_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES review_workspaces(id) ON DELETE CASCADE;

ALTER TABLE ONLY scheduled_job_runs
    ADD CONSTRAINT scheduled_job_runs_job_id_scheduled_jobs_id_fk FOREIGN KEY (job_id) REFERENCES scheduled_jobs(id) ON DELETE CASCADE;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_project_id_projects_id_fk FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE SET NULL;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_source_session_id_chat_sessions_id_fk FOREIGN KEY (source_session_id) REFERENCES chat_sessions(id) ON DELETE SET NULL;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE SET NULL;

ALTER TABLE ONLY telegram_chats
    ADD CONSTRAINT telegram_chats_active_session_id_chat_sessions_id_fk FOREIGN KEY (active_session_id) REFERENCES chat_sessions(id) ON DELETE SET NULL;

ALTER TABLE ONLY work_stream_links
    ADD CONSTRAINT work_stream_links_stream_id_work_streams_id_fk FOREIGN KEY (stream_id) REFERENCES work_streams(id) ON DELETE CASCADE;

ALTER TABLE ONLY work_streams
    ADD CONSTRAINT work_streams_project_id_projects_id_fk FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE SET NULL;

ALTER TABLE ONLY workspace_agent_sessions
    ADD CONSTRAINT workspace_agent_sessions_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE;

ALTER TABLE ONLY workspace_extra_worktrees
    ADD CONSTRAINT workspace_extra_worktrees_workspace_repo_id_workspace_repos_id_ FOREIGN KEY (workspace_repo_id) REFERENCES workspace_repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY workspace_repo_pr
    ADD CONSTRAINT workspace_repo_pr_workspace_repo_id_workspace_repos_id_fk FOREIGN KEY (workspace_repo_id) REFERENCES workspace_repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY workspace_repos
    ADD CONSTRAINT workspace_repos_repo_id_repos_id_fk FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE RESTRICT;

ALTER TABLE ONLY workspace_repos
    ADD CONSTRAINT workspace_repos_workspace_id_workspaces_id_fk FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE;

ALTER TABLE ONLY workspace_review_comments
    ADD CONSTRAINT workspace_review_comments_workspace_repo_id_workspace_repos_id_ FOREIGN KEY (workspace_repo_id) REFERENCES workspace_repos(id) ON DELETE CASCADE;

