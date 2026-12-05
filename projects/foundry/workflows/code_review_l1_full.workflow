# Full-repository L1 review: functional completeness and usability.
#
# The reviewer inspects the whole repository, not one merge request. Findings
# are recorded as Issues; the task itself completes whether or not issues were
# found. The `failed` operation is for tool/runtime failure.

workflow code_review_l1_full {
  title "Full repository L1 review"
  initial review

  role reviewer agent code_review_l1_full


  stage review {
    active reviewer

    operation done
      "检查完成"
      "全仓基础可用性检查已完成。"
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
