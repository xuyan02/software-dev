# One code development task.
#
# create_mr -> develop -> review -> human_review -> merge -> verify -> ended.
#
# A merge failure goes to resolve: the resolver rebases the task branch onto
# the target branch and resolves mechanical conflicts, then the new head goes
# back through human_review (a new head invalidates the old MR approval).
# Merge success goes straight to verify; there is no open-comment pass here.
#
# The reviewer inspects only this task's merge request.

workflow code_develop {
  title "Code development"
  initial merge_request

  role task_merge_request_creator agent code_develop
  role task_developer agent code_develop
  role reviewer agent code_develop
  role acceptor human code_reviewer
  role task_merger agent code_develop
  role resolver agent code_develop
  role verifier agent code_develop

  stage merge_request {
    active task_merge_request_creator

    operation created
      "MR 已创建"
      "任务分支和空 MR 已创建或刷新。"
      by task_merge_request_creator
    {
      enter("develop")
    }

    operation failed
      "MR 创建失败"
      "无法创建任务分支或 MR。"
      by task_merge_request_creator
    {
      vars.result = "failed"
      enter("ended")
    }
  }

  stage develop {
    active task_developer

    operation completed
      "提交开发结果"
      "实现已提交，测试已运行，MR 已刷新。"
      by task_developer
    {
      enter("review")
    }
  }

  stage review {
    active reviewer

    operation approved
      "通过"
      "本任务 MR 符合项目质量要求。"
      by reviewer
    {
      enter("human_review")
    }

    operation rejected
      "打回"
      "本任务 MR 仍有需要修改的问题，退回开发。"
      by reviewer
    {
      enter("develop")
    }
  }

  stage human_review {
    active acceptor

    operation approve
      "批准并合入"
      "人类批准该合并请求。"
      by acceptor
    {
      enter("merge")
    }

    operation reject
      "打回"
      "人类要求继续修改。"
      by acceptor
    {
      enter("develop")
    }
  }

  stage merge {
    active task_merger

    operation merged
      "已合入"
      "代码已合入目标分支。"
      by task_merger
    {
      enter("verify")
    }

    operation failed
      "合入失败"
      "合入失败，交给 resolver 处理分支更新和冲突。"
      by task_merger
    {
      enter("resolve")
    }
  }

  stage resolve {
    active resolver

    operation resolved
      "冲突已解决"
      "任务分支已更新到目标分支并推送；新 head 需要重新人工批准。"
      by resolver
    {
      enter("human_review")
    }

    operation failed
      "无法解决"
      "冲突需要业务代码改动，退回开发处理。"
      by resolver
    {
      enter("develop")
    }
  }

  stage verify {
    active verifier

    operation done
      "验证完成"
      "关联的 Issue 和代码评论已逐条核对：达成的关闭/解决，未达成的写清原因后解绑。"
      by verifier
    {
      vars.result = "completed"
      enter("ended")
    }
  }
}
