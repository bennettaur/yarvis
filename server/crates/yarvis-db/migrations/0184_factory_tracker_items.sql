-- The tracker item a ticket is filed as, on a line with a tracker. tracker_tried_at is set before the
-- one attempt to file it, so a crash in between can't file it twice.
ALTER TABLE factory_tickets
    ADD COLUMN tracker_kind text CHECK (tracker_kind IN ('github', 'azureBoards')),
    ADD COLUMN tracker_number bigint,
    ADD COLUMN tracker_url text,
    ADD COLUMN tracker_tried_at timestamptz,
    ADD COLUMN tracker_linked_at timestamptz,
    ADD COLUMN tracker_closed_at timestamptz;

-- The Azure Boards item over the items of a run with several tickets.
ALTER TABLE factory_runs
    ADD COLUMN tracker_parent bigint,
    ADD COLUMN tracker_parent_tried_at timestamptz,
    ADD COLUMN tracker_parent_closed_at timestamptz;

ALTER TABLE factory_created_issues
    DROP CONSTRAINT factory_created_issues_origin_check,
    ADD CONSTRAINT factory_created_issues_origin_check
        CHECK (origin IN ('chat', 'confirmed', 'chat-unconfirmed', 'pass', 'specialist',
                          'scheduled-task', 'factory'));
