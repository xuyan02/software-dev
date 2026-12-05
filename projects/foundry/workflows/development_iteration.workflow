# Development iteration.
#
# Idle:
#   - a fixed inspector checks the development pool and open comments on the
#     main branch every ten minutes;
#   - it sends `done` only when there is work.
#
# Plan:
#   - selects the comments and Issues for this round, creates one development
#     task, links the Issues and enters waiting.
#
# Waiting:
#   - waits until every development child has settled.
#
# Verify:
#   - checks the finished development tasks with the `code` tool;
#   - creates Issues for unfinished work;
#   - resolves comments for the parts that passed;
#   - returns to idle.

workflow development_iteration {
  title "Development iteration"
  initial idle

  role inspector agent development_iteration
  role planner agent development_iteration
  role checker agent development_iteration

  stage idle {
    active inspector

    operation done
      "有新的开发工作"
      "开发池出现新的 Issue，或主分支出现新的 open 代码评论。"
      by inspector
    {
      enter("plan")
    }
  }

  stage plan {
    active planner

    operation planned
      "开发任务已创建"
      "已选取本轮要处理的评论和 Issue，创建了一个开发任务。"
      by planner
    {
      enter("waiting")
    }

    operation nothing
      "没有可开发的议题"
      "开发池与主分支评论中没有本轮可以立即开始的工作。"
      by planner
    {
      enter("idle")
    }

    operation failed
      "分派失败"
      "读取开发池、评论或创建开发任务失败，本轮不继续。"
      by planner
    {
      enter("idle")
    }
  }

  stage waiting {
    wait_for_children {
      enter("verify")
    }
  }

  stage verify {
    active checker

    operation ready
      "本轮通过"
      "本轮开发任务按质按量完成，相关评论已处理。"
      by checker
    {
      enter("idle")
    }

    operation blocked
      "本轮未通过"
      "存在未完成项，已记录 Issue 或保留未解决评论。"
      by checker
    {
      enter("idle")
    }
  }
}
