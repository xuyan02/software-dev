# Development iteration.
#
# Idle:
#   - a fixed inspector checks the development pool and open comments on the
#     main branch;
#   - it sends `done` only when there is work.
#
# Plan:
#   - creates development tasks up to the project's development_concurrency;
#   - sends `done`; the operation enters `waiting`.
#
# Waiting:
#   - waits until a development slot is free (active children below the
#     project setting); then returns to idle and schedules the next task.
#
# There is no verify stage: a code_develop child verifies and releases its own
# Issue/comment relations after its merge.

workflow development_iteration {
  title "Development iteration"
  initial idle

  role inspector agent development_iteration
  role planner agent development_iteration

  stage idle {
    active inspector

    operation done
      "有新的开发工作"
      "开发池出现未被占用的 Issue，或主分支出现未被占用的 open 代码评论。"
      by inspector
    {
      enter("plan")
    }
  }

  stage plan {
    active planner

    operation done
      "规划完成"
      "已创建一个开发任务，进入等待。"
      by planner
    {
      enter("waiting")
    }
  }

  stage waiting {
    wait_for_children(setting: development_concurrency) {
      enter("idle")
    }
  }
}
