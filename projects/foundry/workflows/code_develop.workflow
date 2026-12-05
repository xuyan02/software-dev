# One code development task.
#
# create_mr -> develop -> L1 -> L2 -> L3 -> L4 -> human_review -> merge
# -> resolve -> ended.
#
# L1-L4 review only the code and comments of this task's merge request. They do
# not review the rest of the repository.

workflow code_develop {
  title "Code development"
  initial merge_request

  role task_merge_request_creator agent code_develop
  role task_developer agent code_develop
  role reviewer_l1 agent code_develop
  role reviewer_l2 agent code_develop
  role reviewer_l3 agent code_develop
  role reviewer_l4 agent code_develop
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
      enter("review_l1")
    }
  }

  stage review_l1 {
    active reviewer_l1

    operation approved
      "通过"
      "代码可以构建、启动，基础可用性成立。"
      by reviewer_l1
    {
      enter("review_l2")
    }

    operation rejected
      "打回"
      "存在基础可用性缺陷，退回开发。"
      by reviewer_l1
    {
      enter("develop")
    }
  }

  stage review_l2 {
    active reviewer_l2

    operation approved
      "通过"
      "主路径完整，主用户旅程可以端到端完成。"
      by reviewer_l2
    {
      enter("review_l3")
    }

    operation rejected
      "打回"
      "主路径缺失或未接通，退回开发。"
      by reviewer_l2
    {
      enter("develop")
    }
  }

  stage review_l3 {
    active reviewer_l3

    operation approved
      "通过"
      "承诺功能完整，实现质量满足要求。"
      by reviewer_l3
    {
      enter("review_l4")
    }

    operation rejected
      "打回"
      "功能不完整或实现质量不合格，退回开发。"
      by reviewer_l3
    {
      enter("develop")
    }
  }

  stage review_l4 {
    active reviewer_l4

    operation approved
      "通过"
      "风格、命名、注释和项目一致性满足要求。"
      by reviewer_l4
    {
      enter("human_review")
    }

    operation rejected
      "打回"
      "存在代码风格问题，退回开发。"
      by reviewer_l4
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
      enter("resolve")
    }

    operation failed
      "合入失败"
      "合入失败，需要继续开发或解决冲突。"
      by task_merger
    {
      enter("develop")
    }
  }

  stage resolve {
    active resolver

    operation resolved
      "评论已处理"
      "本次任务相关代码评论已回复并 resolve。"
      by resolver
    {
      enter("verify")
    }

    operation failed
      "评论未处理完"
      "仍有未解决评论，退回开发处理。"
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
