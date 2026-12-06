# Full-repository L4 review: style, naming and comments.

workflow code_review_l4_full {
  title "Full repository L4 review"
  initial review

  role reviewer agent code_review_l4_full


  stage review {
    active reviewer

    operation done
      "检查完成"
      "全仓风格、命名与注释检查已完成。"
      by reviewer
    {
      vars.result = "completed"
      enter("ended")
    }

    operation failed
      "检查失败"
      "读取仓库或写入检查结果失败。"
      by reviewer
    {
      enter("failed")
    }
  }

  stage failed {
    created {
      set_state failed
    }
  }
}
