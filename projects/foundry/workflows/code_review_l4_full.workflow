# Full-repository L4 review: style, naming and comments.

workflow code_review_l4_full {
  title "Full repository L4 review"
  initial review

  role reviewer agent code_review_l4_full

  var done: bool "检查完成"
  var failed: bool "检查失败"

  stage review {
    active reviewer

    operation done
      "检查完成"
      "全仓风格、命名与注释检查已完成。"
      by reviewer
    {
      vars.done = true
    }

    operation failed
      "检查失败"
      "读取仓库或写入检查结果失败。"
      by reviewer
    {
      vars.failed = true
    }

    action vars.done == true {
      vars.result = "completed"
      enter("ended")
    }

    action vars.failed == true {
      enter("failed")
    }
  }

  stage failed {
    created {
      set_state failed
    }
  }
}
