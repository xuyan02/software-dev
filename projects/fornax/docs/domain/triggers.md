# 触发器

触发器是项目级配置：它在计划时间或用户点击“立即运行”时，用固定流程、输入和模板创建一个 Task。任务仍由 Task Dispatcher 分配角色，触发器不直接执行工作。

## 模型

```text
Trigger
  project_id
  name
  workflow_id
  input
  schedule          # manual / continuous / every:<minutes> / daily@HH:MM (UTC)
  enabled
  title_template
  description_template
  created_by
  next_run_at
  last_run_at
```

```text
TriggerRun
  trigger_id
  task_id
  reason            # scheduled / manual
  triggered_by
  created_at
```

## 行为

- 定时：控制平面每 30 秒扫描 `enabled`、非 `manual` 且 `next_run_at <= now` 的触发器。
- 连续（`continuous`）：一次运行结束后 `next_run_at` 立即回到该次运行的时间，所以它不会
  等到下一个时钟点；上一轮没有可用工作（`continuous_run_is_idle`）时退避 60 分钟
  （`CONTINUOUS_IDLE_BACKOFF_MINUTES`），有工作时立刻重新武装。平台默认的
  `requirements_iteration` / `test_iteration` 触发器就是这一种。
- `every:<minutes>` 与 `daily@HH:MM` 在成功运行后按周期推进 `next_run_at`；失败的定时运行
  退避 15 分钟再到期（`FAILED_RUN_BACKOFF_MINUTES`）。
- 同一触发器已有未完成任务时跳过本次运行，不并发、不排队。
- 手动运行不改变 `next_run_at`，只记录一次 `manual` 运行。
- 任务 input 会自动加入 `trigger_id`、`trigger_name`、`trigger_reason`。
- 可触发的流程限制在白名单内（`SCHEDULABLE_WORKFLOWS`：五个检查流程与 `daily_check`），
  且停用流程（`DISABLED_WORKFLOWS`）一律拒绝：两者都在创建/更新时校验，命中即返回
  `422`（`workflow cannot be triggered: …` / `workflow is disabled: …`）。白名单里的
  `design_consistency_maintenance` 已经停用，所以它实际建不出触发器；控制台的触发器表单
  用同一判据过滤，不列出它。

## API

```text
GET    /api/v1/projects/{project}/triggers
POST   /api/v1/projects/{project}/triggers
PATCH  /api/v1/projects/{project}/triggers/{trigger_id}
DELETE /api/v1/projects/{project}/triggers/{trigger_id}
POST   /api/v1/projects/{project}/triggers/{trigger_id}/run
GET    /api/v1/projects/{project}/triggers/{trigger_id}/runs
```

## 项目页

项目页的“触发器”区域列出名称、流程、计划、状态、上次/下次运行，并提供：

- 立即运行；
- 启用/停用；
- 删除；
- 创建触发器：名称、流程、计划、可选范围。

## 创建示例

```json
{
  "name": "每日设计检查",
  "workflow_id": "design_inspection",
  "schedule": "daily@09:00",
  "input": { "scope": "design/app" }
}
```

`manual` 表示只允许手动运行；`every:60` 表示每 60 分钟；`daily@09:00` 使用 UTC。
