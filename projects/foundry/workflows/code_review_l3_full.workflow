# Full-repository L3 review: completeness and implementation quality.

workflow code_review_l3_full {
  title "Full repository L3 review"
  initial review

  role reviewer agent code_review_l3_full

  var done: bool "检查完成"
  var failed: bool "检查失败"

  stage review {
    active reviewer

    operation done
      "检查完成"
      "全仓完备性与实现质量检查已完成。"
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
