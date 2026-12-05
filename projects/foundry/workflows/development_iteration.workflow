# Development iteration.
#
# Dispatcher:
#   - reads the development pool and code comments on the main branch;
#   - chooses work that fits one round;
#   - writes the plan into each development task description;
#   - links the related Issues and starts the development tasks.
#
# Waiting:
#   - waits until every development child has settled.
#
# Verifier:
#   - checks the finished development tasks with the `code` tool;
#   - creates Issues for unfinished work;
#   - resolves comments for the parts that passed.

workflow development_iteration {
  title "Development iteration"
  initial dispatch

  role planner agent development_iteration
  role checker agent development_iteration

  var decision: string "Decision"
  var wake: bool "收到开发事件"

  stage dispatch {
    active planner

    operation dispatched
      "开发任务已创建"
      "已选批并创建本轮的开发任务。"
      by planner
    {
      vars.decision = "dispatched"
    }

    operation nothing
      "没有可开发的议题"
      "开发池与主分支评论中没有本轮可以立即开始的工作。"
      by planner
    {
      vars.decision = "nothing"
    }

    operation failed
      "分派失败"
      "读取开发池、评论或创建开发任务失败，本轮不继续。"
      by planner
    {
      vars.decision = "failed"
    }

    action vars.decision == "dispatched" {
      vars.decision = ""
      enter("waiting")
    }

    action vars.decision == "nothing" {
      vars.decision = ""
      enter("idle")
    }

    action vars.decision == "failed" {
      vars.decision = ""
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
      vars.decision = "ready"
    }

    operation blocked
      "本轮未通过"
      "存在未完成项，已记录 Issue 或保留未解决评论。"
      by checker
    {
      vars.decision = "blocked"
    }

    action vars.decision == "ready" {
      vars.decision = ""
      enter("dispatch")
    }

    action vars.decision == "blocked" {
      vars.decision = ""
      enter("dispatch")
    }
  }

  stage idle {
    active planner

    operation work_arrived
      "有新的开发工作"
      "开发池出现新的 Issue 或主分支出现新的代码评论。"
      by planner
    {
      vars.wake = true
    }

    action vars.wake == true {
      vars.wake = false
      enter("dispatch")
    }
  }
}
