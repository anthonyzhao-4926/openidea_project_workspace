# Project Workspace

> 面向 OpenIDEA 的项目管理与多项目 AI 开发插件。

**简体中文** | [English](./README.en.md)

`Project Workspace` 为 OpenIDEA 提供一个左侧 **Projects** 面板，用于集中管理本机项目，并通过 **Workspace（工作区）+ Git worktree** 将多个仓库组织在一起。你可以在同一工作区中为每个项目创建独立的工作目录与新分支，并行开展多项目 AI 开发任务，而不必反复 clone、切换分支或担心未提交改动被干扰。

- **项目管理**：自动扫描 `~/code_project`，也支持手动添加任意目录；支持过滤、打开新窗口、显示完整路径与刷新。
- **多项目工作区**：在弹窗中勾选多个项目，统一命名并保存；支持编辑、重命名、删除，以及一键在 OpenIDEA 中打开整个工作区。
- **Git worktree**：为工作区中的项目按需创建独立 worktree 与新分支，隔离并行任务，避免分支切换冲突。

---

## 界面预览

<!-- 图片位置 1：项目面板截图。可将截图保存为 docs/images/projects-panel.png，或修改下方路径。 -->
- Projects 面板总览（工作区列表、项目列表、分组标题按钮、过滤框等）。
  ![Projects 面板总览](./assets/左侧面板.png)

<!-- 图片位置 2：创建工作区弹窗截图。可将截图保存为 docs/images/create-workspace-dialog.png。 -->

- 创建工作区弹窗（左侧可选项目、右侧已选项目、worktree/分支配置）。
  ![创建工作区弹窗](./assets/工作区创建编辑.png)

<!-- 图片位置 3：编辑工作区或展开工作区截图。可将截图保存为 docs/images/workspace-detail.png。 -->

- 工作区使用示例。
  ![工作区使用示例](./assets/工作区使用示例.gif)


---

## 核心功能

### 1. 项目管理

Projects 面板位于 OpenIDEA 左侧，打开后自动扫描 `~/code_project` 下的一层子目录并加载项目。

- **手动添加**：点击 **Projects** 标题右侧的 `+` 按钮添加任意目录，添加的项目会持久化保存。
- **过滤与打开**：顶部过滤框按名称或完整路径即时过滤工作区与项目；点击项目行即可在新窗口中打开。
- **路径与刷新**：分组标题右侧提供显示完整路径开关和 **Refresh** 刷新按钮。

### 2. 多项目工作区

工作区是一组项目及其配置的命名集合，保存在插件存储中，并在磁盘上生成 OpenIDEA 工作区目录。

- **创建**：点击 **Workspaces** 标题右侧按钮打开弹窗，勾选多个项目，选择 worktree 或直接打开模式并设置分支名，命名后点击 **仅保存** 或 **保存并打开**。
- **编辑**：点击工作区行的编辑按钮可修改名称与项目；存量项目的分支名会带出上一次的值并保持锁定、不可修改，已填写分支名的项目也不可切换 worktree/直接打开模式，批量分支输入框同样不可编辑；新增项目默认沿用上一次的新分支名且支持单独修改；增删项目会自动创建或清理对应的 worktree 与分支。
- **打开**：点击工作区行，插件写入 `.openidea/workspace.json` 并在新窗口中一次性加载工作区中的所有项目。
- **删除**：删除前需二次确认，会移除该工作区的 worktree、插件创建的分支、工作区清单及保存记录，**不可撤销**；工作区目录只清理插件创建的文件并在为空时移除，若目录与其他工作区共享则保留目录及其内容。

### 3. Git worktree 隔离

- 为工作区中的项目创建独立 worktree 与新分支，统一放在 `~/code_project/.project_workspaces/<工作区名>/<项目名>` 下，无需重复 clone。
- 新分支优先基于远端默认分支创建，无远端或离线时回退到本地 `HEAD`。
- 不同工作区与项目的分支和改动相互隔离，不影响原项目目录中的未提交改动。

---

## 权限与安全说明

插件只申请完成上述功能所必需的能力，所有高危能力用途如下：

- `process:git`：调用本机 `git` 命令读取分支与远端信息、创建和移除 worktree / 分支，以及检查工作区中的仓库状态。不会修改或上传仓库远端内容。
- `process:mkdir`：创建 `~/code_project/.project_workspaces/<工作区名>/.openidea` 等工作区目录（插件文件 API 只能写文件，不能创建目录）。
- `process:rm`：在删除工作区或从工作区移除项目时，删除插件创建在 `~/code_project/.project_workspaces/<工作区>/<项目>` 下的 worktree，并删除工作区清单文件；不会递归删除工作区目录，只在目录为空时移除，目录归属不唯一（例如大小写不同的工作区名指向同一目录）时保留目录及内容。删除前会请求用户确认，并校验路径确实属于该工作区；不会删除用户另行创建的 linked worktree，如果分支被其他 worktree 占用会保留并报告原因。
- `storage`：保存手动添加的项目、工作区配置以及“添加项目提示”的关闭状态。
- `fs.write:~/code_project/.project_workspaces`：写入工作区内的 `.openidea/workspace.json`，用于在 OpenIDEA 中打开整个工作区。
- `fs.read:~/code_project`（可选）：扫描 `~/code_project` 下的一层项目目录。
- `fs.read:~/code_project/.project_workspaces`（可选）：读取 `~/code_project/.project_workspaces` 下的工作区目录信息。

插件不申请网络能力（`network:` / `net:`），不会联网上传或下载任何数据。

## 许可证

[GPL-3.0](../LICENSE)
