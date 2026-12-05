# Development iteration.
#
# Idle:
#   - a fixed inspector checks the development pool and open comments on the
#     main branch every ten minutes;
#   - it sends `done` only when there is work.
#
# Plan:
#   - selects the comments and Issues for this round, creates one development
#     task, links the Issues and sends `done`;
#   - the operation enters waiting when a child was created, otherwise idle.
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

    operation done
      "本轮规划完成"
      "已创建开发任务，或确认本轮没有可做的工作。"
      by planner
    {
      if count_children("code_develop") > 0 then
        enter("waiting")
      else
        enter("idle")
      end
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
