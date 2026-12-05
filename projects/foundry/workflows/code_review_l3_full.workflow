# Full-repository L3 review: completeness and implementation quality.

workflow code_review_l3_full {
  title "Full repository L3 review"
  initial review

  role reviewer agent code_review_l3_full


  stage review {
    active reviewer

    operation done
      "检查完成"
      "全仓完备性与实现质量检查已完成。"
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
