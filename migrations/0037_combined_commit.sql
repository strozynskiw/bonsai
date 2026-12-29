-- New combined saves link to the exact checkout. No commands or output
-- are copied. NULL same_tree means Git could not confirm the inputs.
ALTER TABLE session_branches ADD COLUMN combined_checkout TEXT;
ALTER TABLE session_branches ADD COLUMN same_tree INTEGER CHECK (same_tree IN (0, 1));

-- Older saves have no reliable link. Where a worker or combined result
-- could have supplied this branch, withhold the parent's checks. A task
-- absorbed by a combined checkout did not itself deliver the branch.
UPDATE session_branches AS b SET same_tree = 0
WHERE EXISTS (
    SELECT 1 FROM subagent_checkouts c
    JOIN recovery_points r ON r.id = c.recovery_id
    WHERE c.session_id = b.session_id AND c.part_of IS NULL
      AND (r.state = 'merged' OR (r.state = 'kept' AND r.branch_name = b.branch))
);
