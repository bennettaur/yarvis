-- How PR verification did over a period, counted when the period ended so the
-- numbers don't move as runs and answers change. Holds titles from the PRs.
CREATE TABLE verification_reports (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    period_start timestamptz NOT NULL,
    period_end timestamptz NOT NULL,
    -- The user's own days a scheduled report covers, the end not included; NULL
    -- for one made by hand. Days, since the moments they start at change with
    -- the time zone the user is in.
    start_date date,
    end_date date,
    numbers jsonb NOT NULL,
    -- When the user was told a scheduled report is ready.
    announced_at timestamptz,
    -- NULL until the user opens it.
    opened_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((start_date IS NULL) = (end_date IS NULL)),
    -- No day is in two scheduled reports, whatever the schedule was changed to.
    CONSTRAINT verification_reports_no_overlap
        EXCLUDE USING gist (daterange(start_date, end_date) WITH &&)
        WHERE (start_date IS NOT NULL)
);
