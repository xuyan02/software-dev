# Long-lived issue triage.
#
# The triage agent inspects the triage pool, performs the first analysis, and
# currently has one disposition: move the Issue to the development pool.

workflow triage {
  title "Issue triage"
  initial triage

  role classifier agent triage

  stage triage {
    active classifier

    operation done
      "本轮分诊完成"
      "当前待分诊 Issue 已处理完。"
      by classifier
    {
      enter("waiting")
    }
  }

  stage waiting {
    active classifier

    operation issue_arrived
      "收到 Issue 事件"
      "有新的 Issue 或 Issue 更新，开始分诊。"
      by classifier
    {
      enter("triage")
    }
  }
}
