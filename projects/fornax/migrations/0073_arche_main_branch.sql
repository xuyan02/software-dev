-- Foundry 0073: Arche's main branch is `main`.
--
-- `source` was a rushed name for the same concept as Arche's own main branch.
-- Rename the stored project setting; control-plane also moves the legacy
-- `source` ref to `main` in each existing Arche repository at startup.
-- The column itself is renamed by migration 0074.

update projects
set design_space_branch = 'main',
    version = version + 1,
    updated_at = now()
where design_space_branch <> 'main';
