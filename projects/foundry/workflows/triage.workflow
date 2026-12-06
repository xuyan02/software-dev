# Long-lived issue triage.
#
# The triage agent inspects the triage pool, performs the first analysis, and
# moves every non-duplicate Issue to the development pool; nothing stays in the
# triage pool. In `waiting` the waiter graph polls the batch every ten minutes;
# the workflow only names the operation that leaves the stage.

workflow triage {
  title "Issue triage"
  initial triage

  role classifier agent triage
  role waiter agent triage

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
    active waiter

    operation issue_arrived
      "发现待分诊 Issue"
      "轮询发现新的待分诊 Issue，开始分诊。"
      by waiter
    {
      enter("triage")
    }
  }
}
