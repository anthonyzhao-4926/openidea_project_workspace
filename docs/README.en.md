# Project Workspace

> Project management and multi-project AI development plugin for OpenIDEA.

**English** | [简体中文](./README.zh-CN.md)

`Project Workspace` provides a **Projects** panel on the left side of OpenIDEA for centrally managing local projects, and organizes multiple repositories into **Workspaces** with **Git worktrees**. You can create an independent working directory and new branch for each project in the same workspace, running parallel multi-project AI development tasks without repeatedly cloning, switching branches, or worrying about interfering with uncommitted changes.

- **Project management**: automatically scans `~/code_project` and also supports manually adding any folder; supports filtering, opening in a new window, showing full paths, and refreshing.
- **Multi-project workspaces**: select multiple projects in a dialog, name them, and save; supports editing, renaming, deleting, and opening the entire workspace in OpenIDEA with one click.
- **Git worktree**: creates isolated worktrees and new branches for workspace projects on demand, isolating parallel tasks and avoiding branch-switch conflicts.

---

## UI Preview

<!-- Image slot 1: Projects panel screenshot. Save the screenshot as docs/images/projects-panel.png, or update the path below. -->
- Projects panel overview (workspace list, project list, group header buttons, filter box, etc.).
  ![Projects panel overview](./assets/左侧面板.png)

<!-- Image slot 2: Create Workspace dialog screenshot. Save the screenshot as docs/images/create-workspace-dialog.png. -->

- Create Workspace dialog (available projects on the left, selected projects on the right, worktree/branch settings).
  ![Create Workspace dialog](./assets/工作区创建编辑.png)

<!-- Image slot 3: Expanded workspace or Edit Workspace dialog screenshot. Save the screenshot as docs/images/workspace-detail.png. -->

- Workspace usage example.
  ![Workspace usage example](./assets/工作区使用示例.gif)


---

## Core Features

### 1. Project management

The Projects panel lives on the left side of OpenIDEA and automatically scans one level of subdirectories under `~/code_project` when opened.

- **Manual add**: click the `+` button on the right side of the **Projects** header to add any folder; added projects are persisted.
- **Filter and open**: the top filter box filters workspaces and projects instantly by name or full path; clicking a project row opens it in a new window.
- **Paths and refresh**: the group header provides a show-full-path switch and a **Refresh** button.

### 2. Multi-project workspaces

A workspace is a named collection of projects and their settings. It is stored in plugin storage and also produced as an OpenIDEA workspace folder on disk.

- **Recover historical workspaces**: on load, workspace manifests under `~/code_project/.project_workspaces` are scanned and merged into storage, so historical workspaces are listed and persisted again even when uninstalling/reinstalling or overwriting the plugin loses plugin storage. Existing records are not duplicated, and deleted workspaces (whose manifests were removed) are not resurrected. `.project_workspace/branch.json` inside the workspace folder records each worktree's source repository, branch and creation record so recovery can restore them; only workspaces with both a manifest and valid `branch.json` are recovered, and folders with missing or invalid metadata are skipped. A plugin-created branch is deleted automatically only when that record still matches the current repository and branch, otherwise the branch is preserved. If a worktree cannot be read via `git`, the path is still listed as a plain project.
- **Create**: click the button on the right side of the **Workspaces** header to open the dialog, pick multiple projects, choose worktree or open-in-place mode and set branch names, then name it and click **Save only** or **Save and open**.
- **Edit**: click the edit button on a workspace row to change its name and projects; existing projects keep their saved branch names locked and uneditable, projects with a branch name cannot switch between worktree and open-in-place mode, and the batch branch input is read-only; newly added projects default to the previous new branch name and can be edited individually; adding or removing projects creates or cleans up the corresponding worktrees and branches.
- **Open**: click a workspace row to write `.openidea/workspace.json` and load all projects of the workspace at once in a new window.
- **Delete**: requires confirmation and removes the workspace's worktrees, plugin-created branches, workspace manifest, and saved record. **This cannot be undone.** The workspace folder is never deleted recursively: only plugin-owned files are removed, and the directory is deleted only when empty; if the directory resolves to the same actual directory as another workspace or exclusivity cannot be confirmed, the manifest, directory and worktrees are preserved. When editing or deleting a workspace, a worktree with uncommitted changes, untracked files, or Git-ignored local files is kept by default with the affected paths listed; local commits on a plugin-created branch or on the worktree's detached HEAD that are not reachable from any other retained branch, remote-tracking branch, tag or stash are also listed together with the affected ref and those commits for a separate confirmation; if the check fails or the user cancels, the worktree and branch are kept. Only after explicit confirmation in a separate dialog are the worktrees force-removed and the branches deleted (irreversible).

### 3. Git worktree isolation

- Creates an isolated worktree and new branch for each project under `~/code_project/.project_workspaces/<workspace folder id>/<project>`, so no repository needs to be cloned again. New workspaces use a random ASCII directory ID independent of the display name (kept across renames), while legacy records keep their existing folder; create, update, open and delete verify ownership against the directory identity resolved by the filesystem.
- New branches are created from the remote default branch when possible, falling back to the local `HEAD` when there is no remote or the network is unavailable.
- Branches and changes are isolated across workspaces and projects, leaving uncommitted changes in the original project directory untouched.

---

## Permissions and security

The plugin requests only the capabilities needed for the features above. The high-risk capabilities are used as follows:

- `process:git`: runs the local `git` command to read branches and remotes, create and remove worktrees and branches, and inspect repositories in a workspace. It does not modify or push to remotes.
- `process:mkdir`: creates workspace directories such as `~/code_project/.project_workspaces/<workspace>/.openidea` (the plugin filesystem API can write files but cannot create directories).
- `process:rm`: removes plugin-created worktrees under `~/code_project/.project_workspaces/<workspace folder id>/<project>` and removes the workspace manifest and `.project_workspace/branch.json` metadata when a workspace is deleted or a project is removed from a workspace. It never recursively deletes a workspace directory: the directory is removed only when empty, and a directory whose actual identity is shared with another workspace (for example names differing only by case or Unicode normalization form) or whose exclusivity cannot be confirmed is preserved with its manifest and worktrees. Destructive removals require user confirmation and are limited to paths owned by that workspace; worktrees with uncommitted changes, untracked files, or Git-ignored local files are preserved by default with the affected paths listed; before deleting a plugin-created branch or cleaning a worktree with detached HEAD it checks whether commits are reachable from any other retained branch, remote-tracking branch, tag or stash and lists the affected ref and its unique commits for a separate confirmation; if the check fails or the user cancels, the worktree and branch are kept; worktrees and branches are force-removed/deleted only after explicit confirmation in a separate dialog; worktrees containing initialized submodules are preserved with a message to clean them manually; linked worktrees created separately are left in place, and a branch still checked out elsewhere is reported instead of being force-removed.
- `storage`: persists manually added projects, workspace settings, and the dismissed state of the add-project hint.
- `fs.write:~/code_project/.project_workspaces`: writes `.openidea/workspace.json` inside a workspace (so OpenIDEA can open the whole workspace at once) and `.project_workspace/branch.json` (the worktree source/branch/creation record used for recovery).
- `fs.read:~/code_project` (optional): scans one level of project directories under `~/code_project`.
- `fs.read:~/code_project/.project_workspaces` (optional): scans historical workspace manifests and reads workspace directory information under `~/code_project/.project_workspaces`, restoring the workspace list after reinstall or overwrite updates.

The plugin requests no network capabilities (`network:` / `net:`) and does not upload or download any data.

## License

[GPL-3.0](../LICENSE)
