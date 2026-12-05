# Development iteration.
#
# Idle:
#   - a fixed inspector checks the development pool and open comments on the
#     main branch;
#   - it sends `done` only when there is work.
#
# Plan:
#   - creates development tasks up to the concurrency limit (5);
#   - sends `done`; the operation enters `waiting`.
#
# Waiting:
#   - waits until fewer than 5 development children are active, i.e. until a
#     slot is free; then returns to idle and schedules the next batch.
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
      "本轮规划完成"
      "本轮本次补位已完成。"
      by planner
    {
      enter("waiting")
    }
  }

  stage waiting {
    wait_for_children(max_active: 4) {
      enter("idle")
    }
  }
}
