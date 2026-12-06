-- M7: sharing. Shared spaces with roles, and items moving between spaces.
--
-- A new migration rather than an edit of 0001: a deployed server has real
-- data, and this upgrades it in place.

-- Roles in a space:
--   owner        everything, plus managing members and the space itself
--   editor       create, edit and delete items
--   contributor  create and edit items, not delete them (nor move them out)
ALTER TABLE space_members DROP CONSTRAINT space_members_role_check;
UPDATE space_members SET role = 'editor' WHERE role = 'member';
ALTER TABLE space_members ADD CONSTRAINT space_members_role_check
    CHECK (role IN ('owner', 'editor', 'contributor'));

-- The change log now keeps one entry per item *and space*, so a move can say
-- both "gone from space A" and "now in space B":
--   present  the item is in this space (its latest change)
--   deleted  the item was deleted
--   moved    the item left this space (it's in another one now)
-- A device that sees only space A removes the item; one that sees both gets
-- the `moved` entry first and the `present` one after it, so keeps it.
ALTER TABLE changes ADD COLUMN state text NOT NULL DEFAULT 'present'
    CHECK (state IN ('present', 'deleted', 'moved'));
UPDATE changes SET state = 'deleted' WHERE deleted;
ALTER TABLE changes ALTER COLUMN state DROP DEFAULT;
DROP INDEX changes_markers;
ALTER TABLE changes DROP COLUMN deleted;
ALTER TABLE changes DROP CONSTRAINT changes_pkey;
ALTER TABLE changes ADD PRIMARY KEY (item_id, space_id);
CREATE INDEX changes_item ON changes(item_id);
CREATE INDEX changes_markers ON changes(changed_at) WHERE state <> 'present';
